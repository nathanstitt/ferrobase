//! A minimal `tracing` collector for the tests of one test binary. It is the global default, because the
//! writer thread logs, not the test thread. It keeps the fields of each event as text. A test finds its own
//! events by a field that only it uses (the request id of its write), because the tests of the binary run at
//! the same time.
use std::{
    collections::BTreeMap,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};

/// One event: its level and its fields as text (the message is the field `message`).
#[derive(Debug, Clone)]
pub struct Logged {
    pub level: tracing::Level,
    pub fields: BTreeMap<String, String>,
}

struct Collector {
    events: Mutex<Vec<Logged>>,
    next: AtomicU64,
}

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_string(), format!("{value:?}"));
    }
}

impl Subscriber for Collector {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(self.next.fetch_add(1, Ordering::SeqCst))
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = BTreeMap::new();
        event.record(&mut Fields(&mut fields));
        self.events.lock().unwrap().push(Logged { level: *event.metadata().level(), fields });
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

static COLLECTOR: OnceLock<&'static Collector> = OnceLock::new();

fn collector() -> &'static Collector {
    COLLECTOR.get_or_init(|| {
        let collector: &'static Collector = Box::leak(Box::new(Collector { events: Mutex::new(Vec::new()), next: AtomicU64::new(1) }));
        tracing::subscriber::set_global_default(Forward(collector)).expect("no other global collector in this test binary");
        collector
    })
}

/// The global collector forwards to the leaked one, so that the tests can read its events.
struct Forward(&'static Collector);

impl Subscriber for Forward {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.0.enabled(metadata)
    }
    fn new_span(&self, span: &Attributes<'_>) -> Id {
        self.0.new_span(span)
    }
    fn record(&self, span: &Id, values: &Record<'_>) {
        self.0.record(span, values);
    }
    fn record_follows_from(&self, span: &Id, follows: &Id) {
        self.0.record_follows_from(span, follows);
    }
    fn event(&self, event: &Event<'_>) {
        self.0.event(event);
    }
    fn enter(&self, span: &Id) {
        self.0.enter(span);
    }
    fn exit(&self, span: &Id) {
        self.0.exit(span);
    }
}

/// Starts the collection. Call it before the first event that a test reads.
pub fn start() {
    collector();
}

/// The events so far whose field `name` has the text `value`.
pub fn with_field(name: &str, value: &str) -> Vec<Logged> {
    collector().events.lock().unwrap().iter().filter(|event| event.fields.get(name).is_some_and(|text| text == value)).cloned().collect()
}
