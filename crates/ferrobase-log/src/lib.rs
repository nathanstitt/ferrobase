//! Log delivery of `serve` (part 1e-4).
//!
//! The crate turns each `tracing` event into a [`line::Line`]: the level, the real target, the message, the fields,
//! the spans and the request id (ruling 1 and 2 of the plan). The delivery layer keeps the lines in the log database
//! ([`database`], [`layer`]); later parts of the crate send the warnings, the errors and the panics to Sentry. Of the
//! workspace it depends on `ferrobase-data` only.
//!
//! In a shard (plan 9-1, ruling 16), each app has its own dispatch ([`OrgDispatch`]), and the helpers of [`spawn`]
//! keep the dispatch of the caller in each task and thread that our code starts.

pub mod database;
pub mod filter;
pub mod layer;
pub mod line;
pub mod read;
pub mod sentry;
pub mod spawn;
#[cfg(feature = "test-support")]
pub mod test_support;

pub use spawn::{ThreadBuilder, spawn, spawn_blocking, thread};

use std::sync::Arc;

use tracing::level_filters::LevelFilter;
use tracing_subscriber::Layer as _;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter, format::Writer};
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::registry::LookupSpan;

/// The lowest level of the stderr layer of an [`OrgDispatch`].
const STDERR_LEVEL: LevelFilter = LevelFilter::INFO;

/// The dispatch of one app: its Delivery (log database, Sentry client) and a stderr layer that adds `org`.
///
/// The delivery starts off: the start of the app opens its log database and binds its Sentry client, as for `serve`.
#[derive(Clone)]
pub struct OrgDispatch {
    /// The dispatch. Each line that our code logs while the work of the app runs goes here.
    pub dispatch: tracing::Dispatch,
    /// The log delivery of the app: its own log database and its own Sentry client.
    pub delivery: layer::Delivery,
}

impl std::fmt::Debug for OrgDispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgDispatch").field("delivery", &self.delivery).finish_non_exhaustive()
    }
}

/// A new dispatch for the app `org` (`None`: the process itself, whose lines carry no org). With `stderr`, each line at
/// `info` and above also goes to stderr, with `org=<org>` first.
#[must_use]
pub fn org_dispatch(org: Option<&str>, stderr: bool) -> OrgDispatch {
    org_dispatch_to(org, stderr.then_some(std::io::stderr))
}

/// [`org_dispatch`] with the writer of the stderr layer (a buffer in a test).
fn org_dispatch_to<W>(org: Option<&str>, writer: Option<W>) -> OrgDispatch
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let (delivery, parts) = layer::Delivery::new(Arc::new(ferrobase_data::SystemClock));
    let stderr = writer.map(|writer| {
        tracing_subscriber::fmt::layer()
            .with_writer(writer)
            .with_ansi(false)
            .log_internal_errors(false)
            .event_format(WithOrg { org: org.map(str::to_owned), inner: tracing_subscriber::fmt::format() })
            .with_filter(STDERR_LEVEL)
    });
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(parts).with(stderr));
    OrgDispatch { dispatch, delivery }
}

/// The format of the stderr layer of an app: `org=<org> ` and then the line of `inner`.
struct WithOrg<F> {
    org: Option<String>,
    inner: F,
}

impl<S, N, F> FormatEvent<S, N> for WithOrg<F>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    N: for<'w> FormatFields<'w> + 'static,
    F: FormatEvent<S, N>,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &tracing::Event<'_>) -> std::fmt::Result {
        if let Some(org) = &self.org {
            write!(writer, "org={org} ")?;
        }
        self.inner.format_event(ctx, writer, event)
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

    impl Buffer {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    #[test]
    fn the_stderr_line_of_an_org_starts_with_its_name() {
        ferrobase_testlog::keep_call_sites_open();
        let (acme, process) = (Buffer::default(), Buffer::default());
        let org = super::org_dispatch_to(
            Some("acme"),
            Some({
                let acme = acme.clone();
                move || acme.clone()
            }),
        );
        let own = super::org_dispatch_to(
            None,
            Some({
                let process = process.clone();
                move || process.clone()
            }),
        );
        tracing::dispatcher::with_default(&org.dispatch, || tracing::info!("line of acme"));
        tracing::dispatcher::with_default(&own.dispatch, || tracing::info!("line of the process"));
        tracing::dispatcher::with_default(&org.dispatch, || tracing::debug!("a debug line"));
        let (acme, process) = (acme.text(), process.text());
        assert!(acme.starts_with("org=acme ") && acme.contains("line of acme"), "{acme}");
        assert!(!acme.contains("line of the process") && !acme.contains("a debug line"), "{acme}");
        assert!(!process.contains("org=") && process.contains("line of the process"), "{process}");
    }
}
