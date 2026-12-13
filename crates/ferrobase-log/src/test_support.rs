//! Test support of the crate (feature `test-support`).

use std::sync::{Arc, Mutex, PoisonError};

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

/// Runs `work` on this thread with a subscriber whose one layer makes a line of each event (at each level) with the
/// clock `clock`, and gives the lines. It calls `ferrobase_testlog::keep_call_sites_open()` first (fact F20).
pub fn lines_of(clock: Arc<dyn Clock>, work: impl FnOnce()) -> Vec<Line> {
    ferrobase_testlog::keep_call_sites_open();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Collect { clock, lines: Arc::clone(&lines) });
    tracing::subscriber::with_default(subscriber, work);
    std::mem::take(&mut *lines.lock().unwrap_or_else(PoisonError::into_inner))
}
