//! The delivery layer: it makes a line of each event that its filter lets through and sends it to the writer of the log
//! database (rulings 4, 9 and 18).

use std::cell::Cell;
use std::fmt;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;

use ferrobase_data::Clock;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Registry, filter::Filtered, reload};

use crate::database::{CHANNEL_LINES, DatabaseConfig, LogError, Message, QUEUE_BYTES, Writer, lock, open_file};
use crate::filter::DeliveryFilter;
use crate::line::{Line, SpanStore, line_of};
use crate::sentry::{PANIC_TARGET, SentryClient, deliver, deliver_panic};
use ::sentry::Hub;

/// The name of the writer thread.
const WRITER_THREAD: &str = "ferrobase-log-writer";
/// The name of the thread of the Sentry transport (fact F8).
const TRANSPORT_THREAD: &str = "sentry-transport";

thread_local! {
    /// True while this thread hands a line to Sentry: an event of that call is not handed again.
    static IN_SENTRY: Cell<bool> = const { Cell::new(false) };
    /// True on the writer thread: a line that the writer emits itself is never queued, so a report cannot loop.
    static IN_WRITER: Cell<bool> = const { Cell::new(false) };
}

/// The layer that the binary puts first on its registry (fact F12): the delivery layer with its reloadable filter.
pub type DeliveryParts = Filtered<DeliveryLayer, reload::Layer<DeliveryFilter, Registry>, Registry>;

/// The queue of the open database. `sender` is none after the stop: a line then counts as dropped.
struct Queue {
    sender: Option<SyncSender<Message>>,
    level: LevelFilter,
}

struct Shared {
    clock: Arc<dyn Clock>,
    /// The reload handle of the filter of the layer of `serve` (`Delivery::new`); none for a delivery of the routing
    /// layer (`Delivery::routed`), which reads `filter` itself.
    handle: Option<reload::Handle<DeliveryFilter, Registry>>,
    /// The filter now: the copy that the routing layer reads.
    filter: RwLock<DeliveryFilter>,
    /// Called after each change of `filter` (the routing layer computes its level again).
    changed: Option<Box<dyn Fn() + Send + Sync>>,
    /// None until the first open.
    queue: RwLock<Option<Queue>>,
    /// The Sentry client, if any. The layer reads it on each event, from each thread (ruling 7).
    sentry: RwLock<Option<SentryClient>>,
    /// The writer thread; the lock also orders an open and a stop.
    writer: Mutex<Option<JoinHandle<()>>>,
    dropped: Arc<AtomicU64>,
    /// The bytes of the lines in the queue (`Line::size`), at most `QUEUE_BYTES`.
    queued: Arc<AtomicUsize>,
    #[cfg(feature = "test-support")]
    hold: Arc<HoldSlot>,
    /// The busy timeout that the next open gives the writer connection (a test sets it long).
    #[cfg(feature = "test-support")]
    busy: Mutex<Option<std::time::Duration>>,
}

/// Tells on stderr, outside `tracing` (the writer is the one that carries `tracing` lines), that the writer ended in a
/// panic: from then on each line is dropped and counted.
struct WriterEnd;

impl Drop for WriterEnd {
    fn drop(&mut self) {
        if std::thread::panicking() {
            report_writer_failure();
        }
    }
}

fn report_writer_failure() {
    // A closed stderr leaves nothing more to do.
    let _ = writeln!(std::io::stderr(), "ferrobase-log-writer: the log writer ended in a panic; log lines are dropped");
}

/// The log delivery of one process: the queue and the writer (and, later, the Sentry client). Clone shares it.
#[derive(Clone)]
pub struct Delivery {
    shared: Arc<Shared>,
}

impl fmt::Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let on = self
            .shared
            .queue
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|queue| queue.sender.is_some());
        f.debug_struct("Delivery").field("database", &if on { "on" } else { "off" }).field("dropped", &self.dropped()).finish()
    }
}

/// The layer: it makes a line of each event that its filter lets through and sends it on (ruling 4).
pub struct DeliveryLayer {
    shared: Arc<Shared>,
}

impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> Layer<S> for DeliveryLayer {
    fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, id: &tracing::span::Id, ctx: Context<'_, S>) {
        SpanStore::on_new_span(attrs, id, &ctx);
    }

    fn on_record(&self, id: &tracing::span::Id, values: &tracing::span::Record<'_>, ctx: Context<'_, S>) {
        SpanStore::on_record(id, values, &ctx);
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        self.shared.deliver(event, &ctx);
    }
}

impl Shared {
    /// Makes a line of `event` and sends it to Sentry and to the queue of the log database, as the filter and the state
    /// of each part say. The filter of the delivery let the event through already.
    fn deliver<S: tracing::Subscriber + for<'a> LookupSpan<'a>>(&self, event: &tracing::Event<'_>, ctx: &Context<'_, S>) {
        let level = *event.metadata().level();
        // The event of the panic hook (plan 9-1, ruling 17) goes to Sentry as the panic event of ruling 13, with a flush,
        // and takes the lock of the client with `try_read`, as the hook did: a panic while a thread holds it for a write
        // sends nothing.
        let panic = event.metadata().target() == PANIC_TARGET;
        let panic_client = if panic { self.live_client() } else { None };
        // Each lock is held for a clone only: no capture and no line is made under a lock, and no two locks are held at
        // once.
        let hub = if panic { None } else { self.sentry_hub(level) };
        // A line of the writer thread is never queued (a report that fills the queue would loop), but it goes to Sentry
        // like each other line: it tells an operator that the log database drops or fails.
        let database = if IN_WRITER.get() {
            None
        } else {
            self.queue
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .filter(|queue| level <= queue.level)
                .map(|queue| queue.sender.clone())
        };
        if hub.is_none() && panic_client.is_none() && database.is_none() {
            return;
        }
        // One line for both parts.
        let line = line_of(event, ctx, self.clock.now_ms());
        if let Some(hub) = hub {
            let _guard = InSentry::enter();
            deliver(&hub, &line);
        }
        if let Some((hub, client)) = panic_client {
            let _guard = InSentry::enter();
            deliver_panic(&hub, client, &line);
        }
        if let Some(sender) = database {
            self.enqueue(sender.as_ref(), line);
        }
    }
}

/// Marks this thread as inside a hand-over to Sentry; the drop clears the mark also after a panic.
struct InSentry;

impl InSentry {
    fn enter() -> InSentry {
        IN_SENTRY.set(true);
        InSentry
    }
}

impl Drop for InSentry {
    fn drop(&mut self) {
        IN_SENTRY.set(false);
    }
}

impl Shared {
    /// The hub of the client for an event at `level`, or none. Not for a thread of the transport (ruling 18: a failed
    /// send would log and send again), and not inside a hand-over of this thread. The in-capture mark is checked before
    /// the lock, so a nested event never takes the read lock again.
    fn sentry_hub(&self, level: tracing::Level) -> Option<Arc<Hub>> {
        if level > tracing::Level::INFO || IN_SENTRY.get() || std::thread::current().name() == Some(TRANSPORT_THREAD) {
            return None;
        }
        self.sentry.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map(SentryClient::hub)
    }

    /// Changes the filter: the copy, the filter of the layer of `serve` (when there is one), and then the level of the
    /// routing layer.
    fn set_filter(&self, change: impl Fn(&mut DeliveryFilter)) {
        change(&mut self.filter.write().unwrap_or_else(std::sync::PoisonError::into_inner));
        // The handle fails only when the subscriber is gone; then no event reaches the layer and no filter is needed.
        if let Some(handle) = &self.handle {
            let _ = handle.modify(&change);
        }
        if let Some(changed) = &self.changed {
            changed();
        }
    }

    /// The filter now.
    fn filter(&self) -> DeliveryFilter {
        *self.filter.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Shared {
    /// Queues `line`; the caller never waits, and a line that cannot be queued counts as dropped. No sender means that
    /// the queue is stopped.
    fn enqueue(&self, sender: Option<&SyncSender<Message>>, line: Line) {
        let Some(sender) = sender else {
            self.dropped.fetch_add(1, Ordering::SeqCst);
            return;
        };
        let size = line.size();
        // The queue has a bound in bytes too: a line over the budget is dropped like a line for a full queue.
        if self.queued.fetch_add(size, Ordering::SeqCst).saturating_add(size) > QUEUE_BYTES {
            self.queued.fetch_sub(size, Ordering::SeqCst);
            self.dropped.fetch_add(1, Ordering::SeqCst);
            return;
        }
        match sender.try_send(Message::Line(line)) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.queued.fetch_sub(size, Ordering::SeqCst);
                self.dropped.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

impl Shared {
    /// The hub and the client of the bound Sentry client, for a panic. `try_read`: a panic while a thread holds the lock
    /// for a write finds it taken and sends nothing, instead of waiting on itself (ruling 13). A thread of the transport
    /// (its consumer would wait on itself) and a thread inside a hand-over (the hub holds its own lock there) get none, as
    /// for each other line (ruling 18).
    fn live_client(&self) -> Option<(Arc<Hub>, Arc<::sentry::Client>)> {
        if IN_SENTRY.get() || std::thread::current().name() == Some(TRANSPORT_THREAD) {
            return None;
        }
        let guard = match self.sentry.try_read() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        guard.as_ref().map(|client| (client.hub(), client.client()))
    }
}

impl Delivery {
    /// A delivery that is off, and its layer with the filter OFF.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> (Delivery, DeliveryParts) {
        let (filter, handle) = reload::Layer::new(DeliveryFilter::OFF);
        let shared = Arc::new(Shared::new(clock, Some(handle), None));
        let parts: DeliveryParts = DeliveryLayer { shared: Arc::clone(&shared) }.with_filter(filter);
        (Delivery { shared }, parts)
    }

    /// A delivery that is off, for the routing layer (`crate::route`): no layer of its own; the routing layer reads its
    /// filter and gives it the events of its org. `changed` runs after each change of the filter.
    pub(crate) fn routed(clock: Arc<dyn Clock>, changed: Box<dyn Fn() + Send + Sync>) -> Delivery {
        Delivery { shared: Arc::new(Shared::new(clock, None, Some(changed))) }
    }

    /// True when the filter of the delivery lets `meta` through.
    pub(crate) fn allows(&self, meta: &tracing::Metadata<'_>) -> bool {
        self.shared.filter().allows(meta)
    }

    /// The most verbose level that the delivery takes now (`OFF`: none).
    pub(crate) fn threshold(&self) -> LevelFilter {
        self.shared.filter().threshold()
    }

    /// Delivers `event` (the routing layer checked the filter).
    pub(crate) fn deliver<S: tracing::Subscriber + for<'a> LookupSpan<'a>>(&self, event: &tracing::Event<'_>, ctx: &Context<'_, S>) {
        self.shared.deliver(event, ctx);
    }
}

impl Shared {
    fn new(
        clock: Arc<dyn Clock>,
        handle: Option<reload::Handle<DeliveryFilter, Registry>>,
        changed: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Shared {
        Shared {
            clock,
            handle,
            filter: RwLock::new(DeliveryFilter::OFF),
            changed,
            queue: RwLock::new(None),
            sentry: RwLock::new(None),
            writer: Mutex::new(None),
            dropped: Arc::new(AtomicU64::new(0)),
            queued: Arc::new(AtomicUsize::new(0)),
            #[cfg(feature = "test-support")]
            hold: Arc::new(Mutex::new(None)),
            #[cfg(feature = "test-support")]
            busy: Mutex::new(None),
        }
    }
}

impl Delivery {
    /// Opens or makes the log database of `data` (rulings 2 and 3), trims it, starts the writer, and turns the
    /// filter on at `config.level`. Synchronous: the caller holds the data-directory lock.
    ///
    /// # Errors
    ///
    /// The file or its directory breaks a rule of ruling 3, SQLite refuses the file, or the database is open already.
    pub fn open_database(&self, data: &Path, config: DatabaseConfig) -> Result<(), LogError> {
        let mut writer_slot = lock(&self.shared.writer);
        if writer_slot.is_some() {
            return Err(LogError::Query("the log database is open already"));
        }
        let opened = open_file(data)?;
        #[cfg(feature = "test-support")]
        if let Some(wait) = *lock(&self.shared.busy) {
            opened.conn.busy_timeout(wait).map_err(|_| LogError::Query("the busy timeout cannot be set"))?;
        }
        let mut writer = Writer::new(
            opened.conn,
            Arc::clone(&self.shared.clock),
            config.keep_days,
            Arc::clone(&self.shared.dropped),
            Arc::clone(&self.shared.queued),
            #[cfg(feature = "test-support")]
            Arc::clone(&self.shared.hold),
        );
        writer.trim(self.shared.clock.now_ms());
        let (sender, queue) = sync_channel(CHANNEL_LINES);
        // The writer's own lines go where this thread's lines go (the helper keeps the dispatch); the layer never queues
        // them.
        let thread = crate::spawn::thread(WRITER_THREAD)
            .spawn(move || {
                IN_WRITER.set(true);
                let _end = WriterEnd;
                writer.run(&queue);
            })
            .map_err(|_| LogError::Query("the log writer thread cannot start"))?;
        *writer_slot = Some(thread);
        *self.shared.queue.write().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Queue { sender: Some(sender), level: config.level });
        self.shared.set_filter(|filter| filter.sqlite = config.level);
        for note in opened.notes {
            note.emit();
        }
        Ok(())
    }

    /// Like `set_sentry(None)`, but the deadline is a message that `cut` sends on the channel it gets (`false`), not a
    /// time (a test fires it).
    #[cfg(feature = "test-support")]
    pub fn close_sentry_until(&self, cut: impl FnOnce(std::sync::mpsc::Sender<bool>)) {
        if let Some(old) = self.swap_sentry(None) {
            old.close_until(cut);
        }
    }

    /// The flush of the panic hook, with a deadline that `cut` fires by sending `false` (a test, no time). Gives whether
    /// the flush ended; true when no client is bound.
    #[cfg(feature = "test-support")]
    pub fn flush_sentry_until(&self, cut: impl FnOnce(std::sync::mpsc::Sender<bool>)) -> bool {
        self.shared.live_client().is_none_or(|(_, client)| crate::sentry::flush_bounded(client, cut, None))
    }

    /// Binds `client` (or none), turns the `sentry` part of the filter on or off, and closes the old client within its
    /// total deadline of 5 s. Blocking: never call it on an async worker. The old client closes after the lock is free,
    /// so a thread that logs never waits for the transport.
    pub fn set_sentry(&self, client: Option<SentryClient>) {
        if let Some(old) = self.swap_sentry(client) {
            old.close();
        }
    }

    fn swap_sentry(&self, client: Option<SentryClient>) -> Option<SentryClient> {
        let on = client.is_some();
        let old = std::mem::replace(&mut *self.shared.sentry.write().unwrap_or_else(std::sync::PoisonError::into_inner), client);
        self.shared.set_filter(|filter| filter.sentry = on);
        old
    }

    /// Returns when each line that was queued before the call is written (or dropped). With no database: at once.
    pub fn flush(&self) {
        let sender = {
            let guard = self.shared.queue.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref().and_then(|queue| queue.sender.clone()) {
                Some(sender) => sender,
                None => return,
            }
        };
        let (answer, wait) = sync_channel(1);
        if sender.send(Message::Flush(answer)).is_err() {
            return;
        }
        // An error means that the writer ended: nothing waits any more.
        let _ = wait.recv();
    }

    /// Writes the lines that wait, writes a last drop report, and ends the writer. Blocking. A second call does
    /// nothing.
    ///
    /// The filter stays on: a line after the stop reaches the layer, finds the closed queue and counts as dropped.
    pub fn stop(&self) {
        let mut writer_slot = lock(&self.shared.writer);
        let Some(thread) = writer_slot.take() else { return };
        let sender =
            self.shared.queue.write().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut().and_then(|queue| queue.sender.take());
        if let Some(sender) = sender {
            // A closed queue means that the writer ended already.
            let _ = sender.send(Message::Stop);
        }
        if thread.join().is_err() {
            report_writer_failure();
        }
    }

    /// The lines dropped so far (a full or closed queue, or a failed batch).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::SeqCst)
    }

    /// The busy timeout of the writer connection of the next `open_database`. A test sets it very long, so that a
    /// stop that waits for a reader hangs and the hang guard shows it.
    #[cfg(feature = "test-support")]
    pub fn set_busy_timeout_for_tests(&self, wait: std::time::Duration) {
        *lock(&self.shared.busy) = Some(wait);
    }

    /// The writer stops before its next batch, with the line that it took in its hand, until the hold is released or
    /// dropped.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hold_writer(&self) -> WriterHold {
        let state = Arc::new(HoldState { phase: Mutex::new(Phase::Armed), changed: std::sync::Condvar::new() });
        *lock(&self.shared.hold) = Some(Arc::clone(&state));
        WriterHold { state }
    }
}

/// Where a hold is armed for the next batch of the writer.
#[cfg(feature = "test-support")]
pub(crate) type HoldSlot = Mutex<Option<Arc<HoldState>>>;

#[cfg(feature = "test-support")]
#[derive(PartialEq, Eq, Clone, Copy)]
enum Phase {
    Armed,
    Reached,
    Released,
}

#[cfg(feature = "test-support")]
pub(crate) struct HoldState {
    phase: Mutex<Phase>,
    changed: std::sync::Condvar,
}

#[cfg(feature = "test-support")]
impl HoldState {
    /// The writer is here with one line in its hand: tell the test and wait for the release.
    pub(crate) fn reach_and_wait(&self) {
        let mut phase = lock(&self.phase);
        if *phase == Phase::Released {
            return;
        }
        *phase = Phase::Reached;
        self.changed.notify_all();
        while *phase != Phase::Released {
            phase = self.changed.wait(phase).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn release(&self) {
        *lock(&self.phase) = Phase::Released;
        self.changed.notify_all();
    }
}

/// A hold on the writer (feature `test-support`). A drop releases it.
#[cfg(feature = "test-support")]
pub struct WriterHold {
    state: Arc<HoldState>,
}

#[cfg(feature = "test-support")]
impl WriterHold {
    /// Returns when the writer waits at the hold with one line in its hand.
    pub fn reached(&self) {
        let mut phase = lock(&self.state.phase);
        while *phase == Phase::Armed {
            phase = self.state.changed.wait(phase).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Lets the writer go on.
    pub fn release(self) {
        drop(self);
    }
}

#[cfg(feature = "test-support")]
impl Drop for WriterHold {
    fn drop(&mut self) {
        self.state.release();
    }
}
