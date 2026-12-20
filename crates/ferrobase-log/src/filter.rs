//! The per-layer filter of the delivery (ruling 9).

use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing_subscriber::layer::{Context, Filter};

/// The targets of `rustls` are held at `ERROR`: a `debug` record of `rustls` holds the host name of a server (fact F12),
/// and a `warn` record of a failed server handshake holds bytes of the client (an illegal SNI host name; plan mail-1a,
/// Task 5). The `error` records of rustls 0.23.48 ("traffic keys exhausted") hold no byte of a connection.
const CAPPED_TARGET: &str = "rustls";
/// A span is kept for its fields when its target starts with this: a line gets the fields of its spans (fact F18).
const SPAN_TARGET: &str = "ferrobase";

/// The filter of the delivery. `Default` is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryFilter {
    /// The lowest level of the log database (`OFF`: no database).
    pub sqlite: LevelFilter,
    /// True when Sentry is on: events at `INFO` and above pass.
    pub sentry: bool,
}

impl DeliveryFilter {
    /// Nothing passes.
    pub const OFF: DeliveryFilter = DeliveryFilter { sqlite: LevelFilter::OFF, sentry: false };

    /// True when the database or Sentry takes lines.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.sqlite != LevelFilter::OFF || self.sentry
    }

    /// The most verbose level that one of the two outputs wants.
    pub(crate) fn threshold(&self) -> LevelFilter {
        let sentry = if self.sentry { LevelFilter::INFO } else { LevelFilter::OFF };
        self.sqlite.max(sentry)
    }

    pub(crate) fn allows(&self, meta: &tracing::Metadata<'_>) -> bool {
        if meta.is_span() {
            return self.is_on() && meta.target().starts_with(SPAN_TARGET);
        }
        if meta.target().starts_with(CAPPED_TARGET) && *meta.level() > tracing::Level::ERROR {
            return false;
        }
        *meta.level() <= self.threshold()
    }
}

impl Default for DeliveryFilter {
    fn default() -> Self {
        DeliveryFilter::OFF
    }
}

impl<S> Filter<S> for DeliveryFilter {
    fn enabled(&self, meta: &tracing::Metadata<'_>, _cx: &Context<'_, S>) -> bool {
        self.allows(meta)
    }

    fn callsite_enabled(&self, meta: &'static tracing::Metadata<'static>) -> Interest {
        if self.allows(meta) { Interest::always() } else { Interest::never() }
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        // A span passes at each level, so an open delivery cannot name a lower hint.
        Some(if self.is_on() { LevelFilter::TRACE } else { LevelFilter::OFF })
    }
}
