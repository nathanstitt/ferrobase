//! The routing layer of a shard (plan 9-1, ruling 16 as the controller changed it in Task 4a): one subscriber for the
//! process (one `Registry`, so a span never crosses a span store) and one delivery for each org.
//!
//! Each instance holds a root span `org` (target [`ORG_TARGET`], field `org = <name>`), and its work runs in it: its open,
//! its requests, its close, and the tasks and threads that the helpers of [`crate::spawn`](mod@crate::spawn) start. For each event, the
//! routing layer takes the nearest `org` span of the scope of the event, and gives the event to the delivery of that org
//! only (its log database and its Sentry client). An event with no `org` span, or with the span of an org that is no
//! longer registered, goes to the delivery of the process. The panic hook (ruling 17) writes in the current span scope
//! of the thread that panics, so a panic goes the same way. The stderr layer of the process prints the span, so each
//! stderr line of an org starts with `org{org=<name>}`.
//!
//! The table of the orgs is a field of a [`LogRoutes`] value, not process-wide state.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, PoisonError, RwLock, Weak};

use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Dispatch, Metadata, Span, Subscriber};
use tracing_log::NormalizeEvent as _;
use tracing_subscriber::Layer;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Filter, SubscriberExt as _};
use tracing_subscriber::registry::{LookupSpan, Registry};

use crate::layer::Delivery;
use crate::line::SpanStore;

/// The target of the `org` span of an instance.
pub const ORG_TARGET: &str = "ferrobase::org";
/// The name of the `org` span.
const ORG_SPAN: &str = "org";
/// A span is kept (for its fields and for the routing) when its target starts with this.
const SPAN_TARGET: &str = "ferrobase";
/// The lowest level of the stderr layer of the process.
const STDERR_LEVEL: LevelFilter = LevelFilter::INFO;

/// The rank of a level: 0 for none, 1 for `error` up to 5 for `trace`.
fn rank(level: LevelFilter) -> u8 {
    match level.into_level() {
        None => 0,
        Some(tracing::Level::ERROR) => 1,
        Some(tracing::Level::WARN) => 2,
        Some(tracing::Level::INFO) => 3,
        Some(tracing::Level::DEBUG) => 4,
        Some(_) => 5,
    }
}

/// The table: the delivery of the process, the delivery of each registered `org` span, and the most verbose level that
/// one of them takes.
struct Routes {
    process: Delivery,
    orgs: RwLock<HashMap<Id, Delivery>>,
    /// The `rank` of the most verbose level of all deliveries.
    level: AtomicU8,
    /// Called once, after the first computation of the next `level_changed` (a test holds a caller there).
    #[cfg(test)]
    pause: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Routes {
    /// The `rank` of the most verbose level of all deliveries now.
    fn most(&self) -> u8 {
        let orgs = self.orgs.read().unwrap_or_else(PoisonError::into_inner);
        rank(orgs.values().map(Delivery::threshold).fold(self.process.threshold(), LevelFilter::max))
    }

    /// Computes `level` again; when it changed, `tracing` asks each call site for its interest again.
    ///
    /// Two callers can run at once (an org that opens its log database, another org that leaves). A caller that
    /// computed before a change of the other one can store an old value after it. So each caller computes again after
    /// its store, and stores again until the value that it stored is the value now. The caller that stores last thus
    /// stores a value that it computed after its store, and a caller that changed the value asks for the interest after
    /// its last store.
    fn level_changed(&self) {
        let mut want = self.most();
        #[cfg(test)]
        {
            // The lock is let go before the pause: another caller takes it meanwhile.
            let pause = self.pause.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(pause) = pause {
                pause();
            }
        }
        let mut changed = false;
        loop {
            changed |= self.level.swap(want, Ordering::SeqCst) != want;
            let now = self.most();
            if now == want {
                break;
            }
            want = now;
        }
        if changed {
            tracing::callsite::rebuild_interest_cache();
        }
    }

    /// The delivery of the event: the one of its nearest `org` span, else the one of the process.
    fn delivery_of<S: Subscriber + for<'a> LookupSpan<'a>>(&self, event: &tracing::Event<'_>, ctx: &Context<'_, S>) -> Delivery {
        let org = ctx.event_scope(event).and_then(|scope| scope.into_iter().find(|span| span.extensions().get::<OrgMark>().is_some()));
        org.and_then(|span| self.orgs.read().unwrap_or_else(PoisonError::into_inner).get(&span.id()).cloned())
            .unwrap_or_else(|| self.process.clone())
    }
}

/// The mark of an `org` span in its extensions.
struct OrgMark;

/// The hook of a delivery of the table: after a change of its filter, the table computes its level again.
fn level_hook(routes: Weak<Routes>) -> Box<dyn Fn() + Send + Sync> {
    Box::new(move || {
        if let Some(routes) = routes.upgrade() {
            routes.level_changed();
        }
    })
}

/// The routing layer.
struct RoutingLayer {
    routes: Arc<Routes>,
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for RoutingLayer {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        SpanStore::on_new_span(attrs, id, &ctx);
        let meta = attrs.metadata();
        if meta.target() == ORG_TARGET
            && meta.name() == ORG_SPAN
            && let Some(span) = ctx.span(id)
        {
            span.extensions_mut().insert(OrgMark);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        SpanStore::on_record(id, values, &ctx);
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        let delivery = self.routes.delivery_of(event, &ctx);
        // A record of the `log` bridge has the target `log` in its static metadata; the filter reads its real target.
        let normalized = event.normalized_metadata();
        if delivery.allows(normalized.as_ref().unwrap_or_else(|| event.metadata())) {
            delivery.deliver(event, &ctx);
        }
    }
}

/// The filter of the routing layer: the spans of our targets, and the events at or below the most verbose level of a
/// delivery. Each delivery applies its own filter after the routing.
struct RouteFilter {
    routes: Arc<Routes>,
}

impl RouteFilter {
    fn allows(&self, meta: &Metadata<'_>) -> bool {
        if meta.is_span() {
            return meta.target().starts_with(SPAN_TARGET);
        }
        rank(LevelFilter::from_level(*meta.level())) <= self.routes.level.load(Ordering::SeqCst)
    }
}

impl<S> Filter<S> for RouteFilter {
    fn enabled(&self, meta: &Metadata<'_>, _cx: &Context<'_, S>) -> bool {
        self.allows(meta)
    }

    fn callsite_enabled(&self, meta: &'static Metadata<'static>) -> Interest {
        match (meta.is_span(), self.allows(meta)) {
            (true, true) => Interest::always(),
            (false, true) => Interest::sometimes(),
            (_, false) => Interest::never(),
        }
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        // A span passes at each level.
        Some(LevelFilter::TRACE)
    }
}

/// The log of a shard process: its one subscriber (the routing layer and, with `stderr`, a stderr layer at `info`), the
/// delivery of the process, and the table of the orgs. Clone shares it.
#[derive(Clone)]
pub struct LogRoutes {
    routes: Arc<Routes>,
    dispatch: Dispatch,
}

impl std::fmt::Debug for LogRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let orgs = self.routes.orgs.read().unwrap_or_else(PoisonError::into_inner).len();
        f.debug_struct("LogRoutes").field("orgs", &orgs).finish_non_exhaustive()
    }
}

impl LogRoutes {
    /// A new log with no org. The delivery of the process starts off. The caller sets [`LogRoutes::dispatch`] as the
    /// global subscriber.
    #[must_use]
    pub fn new(stderr: bool) -> LogRoutes {
        LogRoutes::with_writer(stderr.then_some(std::io::stderr))
    }

    /// [`LogRoutes::new`] with no stderr layer and with `layer` in the one subscriber, beside the routing layer (feature
    /// `test-support`): the subscriber of a test process whose tests also read the lines that they log. The routing is
    /// the same as in a shard.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_test_layer(layer: Box<dyn Layer<Registry> + Send + Sync>) -> LogRoutes {
        LogRoutes::build(None::<fn() -> std::io::Sink>, Some(layer))
    }

    /// [`LogRoutes::new`] with the writer of the stderr layer (a buffer in a test).
    fn with_writer<W>(writer: Option<W>) -> LogRoutes
    where
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    {
        LogRoutes::build(writer, None)
    }

    /// The log with the writer of the stderr layer, and one more layer below the routing layer.
    fn build<W>(writer: Option<W>, extra: Option<Box<dyn Layer<Registry> + Send + Sync>>) -> LogRoutes
    where
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    {
        let clock: Arc<dyn ferrobase_data::Clock> = Arc::new(ferrobase_data::SystemClock);
        let routes = Arc::new_cyclic(|weak: &Weak<Routes>| Routes {
            process: Delivery::routed(Arc::clone(&clock), level_hook(weak.clone())),
            orgs: RwLock::new(HashMap::new()),
            level: AtomicU8::new(0),
            #[cfg(test)]
            pause: std::sync::Mutex::new(None),
        });
        let stderr = writer.map(|writer| {
            tracing_subscriber::fmt::layer().with_writer(writer).with_ansi(false).log_internal_errors(false).with_filter(STDERR_LEVEL)
        });
        let routing = RoutingLayer { routes: Arc::clone(&routes) }.with_filter(RouteFilter { routes: Arc::clone(&routes) });
        // The hold is the outermost layer: a held record reaches none of the others (`crate::held`).
        let inner = tracing_subscriber::registry().with(extra).with(routing).with(stderr);
        let hold = crate::held::Hold::over(&inner);
        let dispatch = Dispatch::new(inner.with(hold));
        LogRoutes { routes, dispatch }
    }

    /// The one subscriber of the process.
    #[must_use]
    pub fn dispatch(&self) -> &Dispatch {
        &self.dispatch
    }

    /// The delivery of the process: the lines with no org.
    #[must_use]
    pub fn process(&self) -> &Delivery {
        &self.routes.process
    }

    /// A new delivery for the org `org` and its `org` span, registered in the table until the drop of the value.
    #[must_use]
    pub fn org(&self, org: &str) -> OrgDispatch {
        let span = tracing::dispatcher::with_default(&self.dispatch, || org_span(org));
        let delivery = Delivery::routed(Arc::new(ferrobase_data::SystemClock), level_hook(Arc::downgrade(&self.routes)));
        let registration = span.id().map(|id| {
            self.routes.orgs.write().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), delivery.clone());
            Registration { routes: Arc::clone(&self.routes), id }
        });
        self.routes.level_changed();
        OrgDispatch { registration, span, delivery }
    }
}

/// The entry of an org in the table; the drop removes it.
struct Registration {
    routes: Arc<Routes>,
    id: Id,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.routes.orgs.write().unwrap_or_else(PoisonError::into_inner).remove(&self.id);
        self.routes.level_changed();
    }
}

/// The log of one app ([`LogRoutes::org`]): its `org` span and its own delivery (log database, Sentry client),
/// registered for the span. The work of the app runs in `span`. The drop ends the registration: a line in the span after
/// it goes to the process.
pub struct OrgDispatch {
    /// First, so that the entry leaves the table before the span can close. None only when the dispatch of the routes
    /// made no span, which its filter never does for the `org` span.
    registration: Option<Registration>,
    /// The `org` span (field `org = <name>`).
    pub span: Span,
    /// The delivery of the app.
    pub delivery: Delivery,
}

impl std::fmt::Debug for OrgDispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgDispatch").field("registered", &self.registration.is_some()).field("delivery", &self.delivery).finish()
    }
}

/// A new root `org` span of the app `org`, in the default dispatch of this thread.
fn org_span(org: &str) -> Span {
    tracing::info_span!(target: ORG_TARGET, parent: None, "org", org = %org)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    /// A writer into a shared buffer.
    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_stderr_line_of_an_org_names_it() {
        ferrobase_testlog::keep_call_sites_open();
        let buffer = Buffer::default();
        let routes = super::LogRoutes::with_writer(Some({
            let buffer = buffer.clone();
            move || buffer.clone()
        }));
        let acme = routes.org("acme");
        tracing::dispatcher::with_default(routes.dispatch(), || {
            acme.span.in_scope(|| tracing::info!("line of acme"));
            tracing::info!("line of the process");
            acme.span.in_scope(|| tracing::debug!("a debug line"));
        });
        let text = String::from_utf8_lossy(&buffer.0.lock().unwrap()).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].contains("org{org=acme}") && lines[0].contains("line of acme"), "{text}");
        assert!(!lines[1].contains("org{") && lines[1].contains("line of the process"), "{text}");
    }

    /// A record of the `log` crate through the bridge, the form in which `tungstenite` logs each frame at `TRACE`.
    fn bridged(level: tracing_log::log::Level, target: &str, marker: &str) {
        tracing_log::format_trace(&tracing_log::log::Record::builder().args(format_args!("{marker}")).level(level).target(target).build())
            .expect("traced");
    }

    /// The hold (`crate::held`) is the outermost layer: a held record reaches no layer of the routes (the stderr layer,
    /// the log database of the process, the test layer), also when each of them takes `TRACE`. A target of another crate
    /// (`tungstenite`, or one that no table names) is held above `DEBUG`, `rustls` above `ERROR`; our own targets keep
    /// `TRACE`. Bridged and native records alike.
    #[test]
    fn a_held_record_reaches_no_layer() {
        use tracing_log::log::Level;
        use tracing_subscriber::Layer as _;
        ferrobase_testlog::keep_call_sites_open();
        let stderr = Buffer::default();
        let tested = Buffer::default();
        let test_layer = {
            let tested = tested.clone();
            tracing_subscriber::fmt::layer()
                .with_writer(move || tested.clone())
                .with_ansi(false)
                .log_internal_errors(false)
                .with_filter(tracing::level_filters::LevelFilter::TRACE)
        };
        let routes = super::LogRoutes::build(
            Some({
                let stderr = stderr.clone();
                move || stderr.clone()
            }),
            Some(Box::new(test_layer)),
        );
        let data = ferrobase_testlog::private_tempdir();
        let config = crate::database::DatabaseConfig { level: tracing::level_filters::LevelFilter::TRACE, keep_days: 14 };
        routes.process().open_database(data.path(), config).expect("the log database opens");
        tracing::dispatcher::with_default(routes.dispatch(), || {
            bridged(Level::Trace, "tungstenite::protocol", "frame-marker");
            bridged(Level::Trace, "some_foreign_crate::module", "foreign-trace-marker");
            bridged(Level::Warn, "rustls::msgs::handshake", "rustls-warn-marker");
            tracing::trace!(target: "some_foreign_crate::native", "native-foreign-trace-marker");
            bridged(Level::Debug, "tungstenite::protocol", "tungstenite-debug-twin");
            bridged(Level::Debug, "some_foreign_crate::module", "foreign-debug-twin");
            bridged(Level::Error, "rustls::common_state", "rustls-error-twin");
            bridged(Level::Trace, "ferrobase_sync::server", "own-trace-twin");
            tracing::trace!(target: "ferrobase::route_test", "native-own-trace-twin");
        });
        routes.process().stop();
        let data = std::fs::canonicalize(data.path()).expect("the directory");
        let query = crate::read::Query { min_level: tracing::Level::TRACE, since: None, grep: None, limit: 100 };
        let (lines, _) = crate::read::read(&crate::database::log_file(&data), &query, 0).expect("the log rows");
        let rows: Vec<String> = lines.iter().map(|line| line.message.clone()).collect();
        let tested = String::from_utf8_lossy(&tested.0.lock().unwrap()).into_owned();
        let stderr = String::from_utf8_lossy(&stderr.0.lock().unwrap()).into_owned();
        for held in ["frame-marker", "foreign-trace-marker", "rustls-warn-marker", "native-foreign-trace-marker"] {
            assert!(!tested.contains(held), "{held} in the test layer: {tested}");
            // The stderr layer here is at INFO, so this leg proves only the rustls WARN; the stderr leg at TRACE is
            // `tungstenite_frames_are_held_at_every_filter` in `ferrobase`'s main.rs.
            assert!(!stderr.contains(held), "{held} on stderr: {stderr}");
            assert!(!rows.iter().any(|row| row == held), "{held} in the log database: {rows:?}");
        }
        for kept in ["tungstenite-debug-twin", "foreign-debug-twin", "rustls-error-twin", "own-trace-twin", "native-own-trace-twin"] {
            assert!(tested.contains(kept), "{kept} in the test layer: {tested}");
            assert!(rows.iter().any(|row| row == kept), "{kept} in the log database: {rows:?}");
        }
        assert!(stderr.contains("rustls-error-twin"), "the stderr layer (at INFO) writes the error of rustls: {stderr}");
    }

    /// The longest wait of a thread of the test below; a failure path only.
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

    /// Review R1 of Task 4a: an org leaves (its `level_changed` computes the old level, then waits at the pause) while
    /// another org opens its log database at `debug` (its `level_changed` stores the new level). The caller that waited
    /// stores its old value last; it must compute again, so that the debug line of the open org still reaches its log
    /// database. Mutation: one computation and one store (no second computation) -> the debug line is lost.
    #[test]
    fn a_level_that_a_late_caller_computed_before_a_change_is_not_kept() {
        ferrobase_testlog::keep_call_sites_open();
        let routes = super::LogRoutes::new(false);
        let open = routes.org("open");
        let leaving = routes.org("leaving");
        let (paused, wait_paused) = std::sync::mpsc::channel();
        let (go, wait_go) = std::sync::mpsc::channel::<()>();
        *routes.routes.pause.lock().unwrap() = Some(Box::new(move || {
            let _ = paused.send(());
            // The test sends once; a drop of the sender also ends the wait.
            let _ = wait_go.recv();
        }));
        let leaver = crate::spawn_thread(move || drop(leaving));
        wait_paused.recv_timeout(HANG_GUARD).expect("the caller that leaves waits at the pause");

        let data = ferrobase_testlog::private_tempdir();
        let config = crate::database::DatabaseConfig { level: tracing::level_filters::LevelFilter::DEBUG, keep_days: 14 };
        open.delivery.open_database(data.path(), config).expect("the log database opens");
        go.send(()).expect("the caller still waits");
        leaver.join().expect("the caller that leaves ends");

        tracing::dispatcher::with_default(routes.dispatch(), || {
            open.span.in_scope(|| tracing::debug!(target: "ferrobase::test", marker = "debug-line-of-the-open-org", "routed"));
        });
        open.delivery.stop();
        let data = std::fs::canonicalize(data.path()).expect("the directory");
        let query = crate::read::Query {
            min_level: tracing::Level::TRACE,
            since: None,
            grep: Some("debug-line-of-the-open-org".to_owned()),
            limit: 10,
        };
        let (lines, _) = crate::read::read(&crate::database::log_file(&data), &query, 0).expect("the log rows");
        assert_eq!(lines.len(), 1, "the debug line of the open org is in its log database");
    }
}
