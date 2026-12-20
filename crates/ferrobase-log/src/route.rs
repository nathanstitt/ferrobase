//! The routing layer of a shard (plan 9-1, ruling 16 as the controller changed it in Task 4a): one subscriber for the
//! process (one `Registry`, so a span never crosses a span store) and one delivery for each org.
//!
//! Each instance holds a root span `org` (target [`ORG_TARGET`], field `org = <name>`), and its work runs in it: its open,
//! its requests, its close, and the tasks and threads that the helpers of [`crate::spawn`] start. For each event, the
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
use tracing_subscriber::Layer;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Filter, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;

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
}

impl Routes {
    /// Computes `level` again; when it changes, `tracing` asks each call site for its interest again.
    fn level_changed(&self) {
        let orgs = self.orgs.read().unwrap_or_else(PoisonError::into_inner);
        let most = orgs.values().map(Delivery::threshold).fold(self.process.threshold(), LevelFilter::max);
        drop(orgs);
        if self.level.swap(rank(most), Ordering::SeqCst) != rank(most) {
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
        if delivery.allows(event.metadata()) {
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

    /// [`LogRoutes::new`] with the writer of the stderr layer (a buffer in a test).
    fn with_writer<W>(writer: Option<W>) -> LogRoutes
    where
        W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    {
        let clock: Arc<dyn ferrobase_data::Clock> = Arc::new(ferrobase_data::SystemClock);
        let routes = Arc::new_cyclic(|weak: &Weak<Routes>| Routes {
            process: Delivery::routed(Arc::clone(&clock), level_hook(weak.clone())),
            orgs: RwLock::new(HashMap::new()),
            level: AtomicU8::new(0),
        });
        let stderr = writer.map(|writer| {
            tracing_subscriber::fmt::layer().with_writer(writer).with_ansi(false).log_internal_errors(false).with_filter(STDERR_LEVEL)
        });
        let routing = RoutingLayer { routes: Arc::clone(&routes) }.with_filter(RouteFilter { routes: Arc::clone(&routes) });
        let dispatch = Dispatch::new(tracing_subscriber::registry().with(routing).with(stderr));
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
        OrgDispatch { registration, span, delivery: Some(delivery) }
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

/// The log of one app: its `org` span and, when the process has a [`LogRoutes`], its own delivery (log database, Sentry
/// client), registered for the span. The work of the app runs in `span`. The drop ends the registration: a line in the
/// span after it goes to the process.
pub struct OrgDispatch {
    /// First, so that the entry leaves the table before the span can close.
    registration: Option<Registration>,
    /// The `org` span (field `org = <name>`).
    pub span: Span,
    /// The delivery of the app; none when the process has no [`LogRoutes`].
    pub delivery: Option<Delivery>,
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

/// The log of the app `org`: registered in `routes` when the process has them, else only an `org` span (its lines go
/// where each other line of the process goes).
#[must_use]
pub fn org_dispatch(routes: Option<&LogRoutes>, org: &str) -> OrgDispatch {
    match routes {
        Some(routes) => routes.org(org),
        None => OrgDispatch { registration: None, span: org_span(org), delivery: None },
    }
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
}
