//! The WebSocket server: one task for each connection, a hub that fans each commit out to them.
//!
//! A connection task handles one thing at a time, in arrival order: a client message or a commit
//! from its channel. While a `sub` or an `agg` waits for its permit and its query (one pending slot), the task keeps reading: it
//! answers a `ping` at once, and queues the other client frames and the commits. After the answer it
//! handles the queued commits one at a time (the sequence number of the answer drops what it has
//! already read), then the queued frames.
//!
//! A subscription to a dependent collection (a read rule with `exists`) is not decided in memory: after
//! a commit that can change it, the connection task queries its rows again and sends the difference from
//! what it sent before. The query can read a state after the commit that it handles; the subscription's
//! `synced_seq` then skips the commits that the query has read already (see `Subscription::synced_seq`).
//!
//! A live aggregate is not queried in a commit's step either: a commit that can change it only marks it
//! dirty. The task loop waits on a timer for the earliest dirty aggregate whose interval has passed since
//! its last query (`Limits::aggregate_interval`); when the timer fires and the connection is not busy, the
//! re-run of that aggregate becomes the connection's pending query, as a `sub` does (`Connection::start_rerun`):
//! the task keeps reading meanwhile. Its answer is an `aggChange` when the groups changed. After the answer
//! the queued commits, then the queued client frames, are handled before the next due re-run starts.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use ferrobase_data::{
    AggregateQuery, AggregateSnapshot, CollectionName, Commit, Database, Delta, Expr, Extent, Group, MAX_SNAPSHOT_ROWS, Op, OrderTerm,
    QueryError, Resume, Row, RowId, Scalar, Snapshot, User, UserId, Value, Window, WindowEnd, WriteKey, effective_filter,
};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::sync::{
    Notify, Semaphore,
    mpsc::{self, error::TrySendError},
    oneshot,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::derive_accept_key,
        protocol::{CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode},
    },
};
use tracing::{Instrument, Span, field::Empty};

use crate::{
    limits::{AllowedOrigin, HubConfig, Limits, TokenBucket},
    matching::{changed_ids, diff, event_for, fingerprint, id_of},
    protocol::{
        AGGREGATE_PROTOCOL, ClientMessage, ErrorBody, Event, HelloProtocol, MAX_ID_BYTES, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION,
        ServerMessage, Supported, UntilValue, WireLimits, collection_name, hello_protocol, parse_failure, rate_limited,
    },
};

/// The close code that follows the `unsupported_protocol` error: the `hello`'s protocol version is
/// outside the range that the server serves. A client does not reconnect after it.
pub const CLOSE_UNSUPPORTED_PROTOCOL: u16 = 4001;

/// The close code of a frame that is larger than the limit: "message too big".
pub const CLOSE_FRAME_TOO_LARGE: u16 = 1009;

/// The close code of a connection that the server cannot take now: "try again later". Its reason is
/// `too_many_connections` (the user holds the most connections) or `fell_behind` (the hub dropped the
/// connection, because it did not take its commits). A client reconnects with its back-off.
pub const CLOSE_TRY_AGAIN: u16 = 1013;

/// The close code of a connection that sent no frame for the idle time, or no valid `hello` in the
/// pre-hello time. A client reconnects.
pub const CLOSE_IDLE: u16 = 4000;

/// The close code after an `unknown_user` error: the server does not know the user of the `hello`. A client
/// stops: it does not reconnect.
pub const CLOSE_UNKNOWN_USER: u16 = 4002;

/// The text that starts the input of the session fingerprint; a change of the fingerprint's input is a new tag.
const SESSION_TAG: &[u8] = b"ferrobase-session-1";

/// The session fingerprint of `ready`: the first 16 bytes, as 32 lower-case hex characters, of SHA-256 over
/// the bytes of `"ferrobase-session-1"`, the database id (8 bytes, big endian), then the schema version, the
/// user id and the user's role, each as its length in bytes (8 bytes, big endian) and then its UTF-8 bytes.
/// The lengths keep the fields apart: no split of the same bytes between two fields gives the same input.
///
/// Two connections get the same fingerprint when the database, the schema version, the user id and the
/// role are the same. It is a hash: it holds no input in clear.
#[must_use]
pub fn session_fingerprint(database_id: u64, schema_version: &str, user: &User) -> String {
    let mut hash = Sha256::new();
    hash.update(SESSION_TAG);
    hash.update(database_id.to_be_bytes());
    for field in [schema_version, user.id.as_str(), user.role.as_str()] {
        // A usize fits in a u64 on every target that Rust supports.
        hash.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize().iter().take(16).fold(String::with_capacity(32), |mut text, byte| {
        text.push_str(&format!("{byte:02x}"));
        text
    })
}

/// The most commits that one connection's channel holds. A connection whose task falls this far
/// behind is dropped, because the writer thread must never wait for a client.
pub const COMMIT_BUFFER: usize = 1024;

/// The most live subscriptions that one connection holds, aggregates included: an aggregate counts as one.
/// A `sub` or an `agg` beyond it gets an `error` frame with its id and the code `too_many_subscriptions`;
/// an `unsub` frees a slot. Each subscription to a dependent collection costs a query after each commit
/// that can change it, and each aggregate at most one query in each `Limits::aggregate_interval`, so the
/// limit bounds the work that one connection can ask of the server.
pub const MAX_SUBSCRIPTIONS: usize = 100;

/// The most live aggregates that one connection holds. An `agg` beyond it gets an `error` frame with its id
/// and the code `too_many_aggregates`; an `unsub` frees a place. Each aggregate also counts against
/// `MAX_SUBSCRIPTIONS`. An aggregate holds at most `ferrobase_data::MAX_GROUPS` groups, so a connection
/// holds at most `MAX_AGGREGATES` times that many.
pub const MAX_AGGREGATES: usize = 16;

/// The most snapshot rows that the live subscriptions of one connection hold in total. Each
/// subscription counts the rows of its snapshot when the snapshot is sent, or the rows of its delta when
/// the delta is sent (the server does not know which rows the client held before), also rows that another
/// subscription of the connection holds too; rows that enter a subscription later are not counted (the
/// server keeps no state for them). A `sub` whose snapshot or delta would take the connection past it gets
/// `too_many_rows` and nothing is kept; a `sub` on a connection that holds the limit already gets it
/// before any query runs. An `unsub`, or a subscription that ends, frees its count.
pub const MAX_CONNECTION_ROWS: usize = 100_000;

/// The most change-feed queries (the queries of dependent subscriptions after a commit) that run at once,
/// over all connections of a hub. They take a permit before their blocking task; writes, `hello`, the
/// snapshot of a `sub` or an `agg` and the re-runs of live aggregates do not (a re-run takes one of
/// `AGGREGATE_QUERY_PERMITS`), so a flood of other queries cannot make a feed query wait, and a flood of feed
/// queries cannot make the others wait for a thread. A connection waits for its feed query in its commit's
/// step: it reads no frame meanwhile, so these permits must never wait behind a long scan.
/// Four is the number of readers that the database opens at start: SQLite runs that many WAL reads side
/// by side, and the threads that are left serve the writes and the other connections. A connection that
/// waits for a permit is slower; its commits wait in its channel, which `COMMIT_BUFFER` bounds.
pub const FEED_QUERY_PERMITS: usize = 4;

/// The most re-runs of live aggregates (spec section 8.5) whose queries run at once, over all connections of a
/// hub. A re-run takes one of these permits, and no other: an aggregate scans every row of its collection
/// that its user may read, so a re-run can take long, and the feed queries of dependent subscriptions (which
/// `FEED_QUERY_PERMITS` bounds, and which a connection waits for in its commit's step) must never wait behind
/// re-runs. The first answer of an `agg` takes a permit of `SUB_QUERY_PERMITS`, as a `sub` does. Four, as
/// `FEED_QUERY_PERMITS`: with both kinds busy, eight reads run beside the writer.
pub const AGGREGATE_QUERY_PERMITS: usize = 4;

/// The own queue of a connection whose `sub` waits holds at most this many times `COMMIT_BUFFER` commits
/// (see `Connection::queued`); one more closes it with `fell_behind`.
const QUEUE_FACTOR: usize = 8;

/// The most queries of `sub` (a snapshot, an ordered window or a delta) and of `agg` (an aggregate) that run
/// at once, over all connections of a hub. A `sub` or an `agg` takes a permit before its query and gives it
/// back after; a query that
/// finds none waits, in the order of arrival (a tokio semaphore is fair). Without this bound, the clients
/// of a restarted server that reconnect in the same instant would each open a read transaction, and these
/// also hold back the checkpoints of the WAL. The permits are not those of `FEED_QUERY_PERMITS`: a feed query
/// and a `sub` do not wait for each other. While a `sub` of a connection waits, its task keeps reading: it
/// answers `ping` at once, and queues the other client frames and its commits (at most `QUEUE_FACTOR` times
/// `COMMIT_BUFFER` commits), so that a wait that the server makes neither closes it as a slow client nor
/// looks like a dead socket to the client.
pub const SUB_QUERY_PERMITS: usize = 8;

/// The open sockets of a hub, in all and for each user.
#[derive(Default)]
struct Slots {
    sockets: AtomicUsize,
    /// The connections that each user holds (only users with at least one).
    users: Mutex<HashMap<UserId, usize>>,
}

impl Slots {
    fn users(&self) -> MutexGuard<'_, HashMap<UserId, usize>> {
        // The map has no invariant that a panic can break half way.
        self.users.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One place of the total limit. It is taken at the upgrade and held by the connection's task: it is
/// given back when the task ends, on every way out (a return, an error, a panic or a dropped future).
#[must_use = "dropping the slot gives the place back"]
struct SocketSlot {
    slots: Arc<Slots>,
}

impl Drop for SocketSlot {
    fn drop(&mut self) {
        self.slots.sockets.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One place of a user's limit. It is taken at a successful `hello`, kept in the connection's session,
/// and given back on every way out of the connection's task, as a [`SocketSlot`] is.
#[must_use = "dropping the slot gives the place back"]
struct UserSlot {
    slots: Arc<Slots>,
    user: UserId,
}

impl Drop for UserSlot {
    fn drop(&mut self) {
        let mut users = self.slots.users();
        if let Some(count) = users.get_mut(&self.user) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                users.remove(&self.user);
            }
        }
    }
}

/// What the hub keeps for one connection.
struct Feed {
    commits: mpsc::Sender<Arc<Commit>>,
    /// Dropped with the feed. The connection task then closes its socket: a hub that drops a
    /// connection must not leave a client that waits for commits that never come.
    _closer: oneshot::Sender<()>,
}

/// The receiving ends of a connection's `Feed`.
struct FeedReceiver {
    commits: mpsc::Receiver<Arc<Commit>>,
    closed: oneshot::Receiver<()>,
}

type Connections = Arc<Mutex<HashMap<u64, Feed>>>;

fn locked(connections: &Connections) -> MutexGuard<'_, HashMap<u64, Feed>> {
    // The map has no invariant that a panic can break half way.
    connections.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The connections of one server and the database they use. Each commit goes to every connection
/// that has sent `hello`.
pub struct Hub {
    connections: Connections,
    limits: Limits,
    allowed_origins: Vec<AllowedOrigin>,
    write_key_retention: std::time::Duration,
    next_id: AtomicU64,
    database: OnceLock<Arc<Database>>,
    /// The schema version of the attached database; set with `database`.
    schema_version: OnceLock<String>,
    counters: Arc<Counters>,
    slots: Arc<Slots>,
    /// The permits of the change-feed queries: `FEED_QUERY_PERMITS`, or the count given to `with_limits`.
    feed_permits: Arc<Semaphore>,
    /// The permits of the queries of `sub`: `SUB_QUERY_PERMITS`, or the count given to `with_sub_queries`.
    sub_permits: Arc<Semaphore>,
    /// The permits of the re-runs of live aggregates: `AGGREGATE_QUERY_PERMITS`, or `Limits::aggregate_queries`.
    aggregate_permits: Arc<Semaphore>,
}

/// How many queries of `sub` wait for a permit, run now, and ran at once at most, for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SubQueries {
    /// The `sub` frames that wait for a permit.
    pub waiting: usize,
    /// The queries that run now.
    pub running: usize,
    /// The most queries that ever ran at once.
    pub peak: usize,
    /// The commits that connections hold in their own queues while their `sub` waits for a permit or for its query.
    pub queued_commits: usize,
    /// The most frames that one send of a connection carried.
    pub peak_frames_per_send: usize,
}

/// Counts one thing up for as long as it lives, on every way out (also a dropped future or a panic).
struct Tally {
    counters: Arc<Counters>,
    count: fn(&Counters) -> &AtomicUsize,
}

impl Tally {
    fn new(counters: &Arc<Counters>, count: fn(&Counters) -> &AtomicUsize) -> Tally {
        count(counters).fetch_add(1, Ordering::Relaxed);
        Tally { counters: counters.clone(), count }
    }
}

impl Drop for Tally {
    fn drop(&mut self) {
        (self.count)(&self.counters).fetch_sub(1, Ordering::Relaxed);
    }
}

/// The counters behind `FeedCounts`.
#[derive(Default)]
struct Counters {
    skipped_commits: AtomicU64,
    ahead_reads: AtomicU64,
    partly_ahead_reads: AtomicU64,
    /// The highest commit number that `on_commit` has seen.
    latest_commit: AtomicU64,
    sub_waiting: AtomicUsize,
    sub_running: AtomicUsize,
    sub_peak: AtomicUsize,
    rerun_waiting: AtomicUsize,
    rerun_running: AtomicUsize,
    rerun_peak: AtomicUsize,
    queued_commits: AtomicUsize,
    peak_frames_per_send: AtomicUsize,
    /// The live aggregate queries that ran (`Hub::aggregate_queries`).
    aggregate_queries: AtomicU64,
    /// The live aggregates of all connections that are dirty now (a query of one runs while it is dirty).
    unsettled_aggregates: AtomicUsize,
    /// Wakes `Hub::aggregates_settled` when `unsettled_aggregates` goes to 0.
    settled: Notify,
}

impl Counters {
    /// Counts one more dirty aggregate.
    fn aggregate_dirty(&self) {
        self.unsettled_aggregates.fetch_add(1, Ordering::SeqCst);
    }

    /// Counts one dirty aggregate less (it ran, or it ended), and wakes the waiters at 0.
    fn aggregate_settled(&self) {
        if self.unsettled_aggregates.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.settled.notify_waiters();
        }
    }
}

/// How many live queries of aggregates (re-runs after a commit) wait for a permit and run now, over all
/// connections of a hub, for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AggregateReruns {
    /// The re-runs that wait for a permit of `AGGREGATE_QUERY_PERMITS`.
    pub waiting: usize,
    /// The re-runs whose query runs now.
    pub running: usize,
}

/// Which counters of `Counters` a kind of permitted query (`permitted_query`) keeps.
#[derive(Clone, Copy)]
struct QueryCounts {
    waiting: fn(&Counters) -> &AtomicUsize,
    running: fn(&Counters) -> &AtomicUsize,
    peak: fn(&Counters) -> &AtomicUsize,
}

/// The queries of `sub` and `agg` (`Hub::sub_queries`).
const SUB_COUNTS: QueryCounts = QueryCounts {
    waiting: |counters| &counters.sub_waiting,
    running: |counters| &counters.sub_running,
    peak: |counters| &counters.sub_peak,
};

/// The re-runs of live aggregates (`Hub::aggregate_reruns`).
const RERUN_COUNTS: QueryCounts = QueryCounts {
    waiting: |counters| &counters.rerun_waiting,
    running: |counters| &counters.rerun_running,
    peak: |counters| &counters.rerun_peak,
};

/// What the change feed of dependent subscriptions did, summed over all connections of a hub, for
/// tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FeedCounts {
    /// Commits that a queried subscription skipped, because an earlier full query had read their state already.
    pub skipped_commits: u64,
    /// Change-feed queries that read a state after the commit that they handled.
    pub ahead_reads: u64,
    /// Of `ahead_reads`, those whose state was not the newest either: a later commit had reached the
    /// hub when the query ended. Such a query read some, not all, of the commits after its own.
    pub partly_ahead_reads: u64,
}

impl Hub {
    /// A hub with no database yet: `attach` gives it one. It has the limits of the spec
    /// (`HubConfig::default()`).
    pub fn new() -> Arc<Hub> {
        Hub::with_config(HubConfig::default())
    }

    /// A hub whose connections buffer at most `commits` commits each. `new` uses `COMMIT_BUFFER`.
    ///
    /// # Panics
    ///
    /// When `commits` is 0, at the first `hello`.
    pub fn with_commit_buffer(commits: usize) -> Arc<Hub> {
        Hub::with_config(HubConfig { limits: Limits { commit_buffer: commits, ..Limits::default() }, ..HubConfig::default() })
    }

    /// A hub whose connections buffer at most `commits` commits each, and whose change-feed queries run
    /// at most `feed_queries` at a time. `new` uses `COMMIT_BUFFER` and `FEED_QUERY_PERMITS`.
    ///
    /// # Panics
    ///
    /// When `commits` is 0, at the first `hello`. When `feed_queries` is 0, no change-feed query ever
    /// runs: give at least 1.
    pub fn with_limits(commits: usize, feed_queries: usize) -> Arc<Hub> {
        Hub::with_config(HubConfig { limits: Limits { commit_buffer: commits, feed_queries, ..Limits::default() }, ..HubConfig::default() })
    }

    /// A hub whose queries of `sub` run at most `sub_queries` at a time. `new` uses `SUB_QUERY_PERMITS`.
    ///
    /// # Panics
    ///
    /// When `sub_queries` is 0, no `sub` is ever answered: give at least 1.
    pub fn with_sub_queries(sub_queries: usize) -> Arc<Hub> {
        Hub::with_config(HubConfig { limits: Limits { sub_queries, ..Limits::default() }, ..HubConfig::default() })
    }

    /// A hub with this configuration: its limits and its allowed origins.
    ///
    /// # Panics
    ///
    /// When `commit_buffer` is 0, at the first `hello`. When `feed_queries`, `sub_queries` or
    /// `aggregate_queries` is 0, no query of that kind ever runs: give at least 1.
    pub fn with_config(config: HubConfig) -> Arc<Hub> {
        let HubConfig { limits, allowed_origins, write_key_retention } = config;
        Arc::new(Hub {
            connections: Connections::default(),
            feed_permits: Arc::new(Semaphore::new(limits.feed_queries)),
            sub_permits: Arc::new(Semaphore::new(limits.sub_queries)),
            aggregate_permits: Arc::new(Semaphore::new(limits.aggregate_queries)),
            limits,
            allowed_origins,
            write_key_retention,
            next_id: AtomicU64::new(1),
            database: OnceLock::new(),
            schema_version: OnceLock::new(),
            counters: Arc::default(),
            slots: Arc::default(),
        })
    }

    /// Takes a place of the total limit, or `None` when the hub holds `max_connections` sockets.
    fn admit_socket(&self) -> Option<SocketSlot> {
        let max = self.limits.max_connections;
        self.slots.sockets.try_update(Ordering::SeqCst, Ordering::SeqCst, |open| (open < max).then_some(open + 1)).ok()?;
        Some(SocketSlot { slots: self.slots.clone() })
    }

    /// Takes a place of `user`'s limit, or `None` when the user holds `max_connections_per_user` connections.
    fn admit_user(&self, user: &UserId) -> Option<UserSlot> {
        let mut users = self.slots.users();
        let count = users.get(user).copied().unwrap_or(0);
        if count >= self.limits.max_connections_per_user {
            return None;
        }
        users.insert(user.clone(), count + 1);
        Some(UserSlot { slots: self.slots.clone(), user: user.clone() })
    }

    /// The limits that `ready` tells a client.
    fn wire_limits(&self) -> WireLimits {
        WireLimits {
            max_frame_bytes: self.limits.max_frame_bytes,
            max_limit: ferrobase_data::MAX_LIMIT,
            max_snapshot_rows: MAX_SNAPSHOT_ROWS,
            max_subscriptions: MAX_SUBSCRIPTIONS,
            write_key_retention_seconds: self.write_key_retention.as_secs(),
            rate_per_second: self.limits.rate_per_second,
            rate_burst: self.limits.rate_burst,
        }
    }

    /// The sockets that are open now: from the upgrade, before `hello`, to the end of the connection's task.
    /// A test and diagnostic reading.
    #[must_use]
    pub fn open_sockets(&self) -> usize {
        self.slots.sockets.load(Ordering::SeqCst)
    }

    /// The connections that `user` holds now: those with a successful `hello`, until the end of their task.
    #[must_use]
    pub fn user_connections(&self, user: &UserId) -> usize {
        self.slots.users().get(user).copied().unwrap_or(0)
    }

    /// Takes every free permit of the queries of `sub` and holds them until the guard is dropped. A test
    /// hook, to make the `sub` frames wait deterministically.
    #[cfg(feature = "test-support")]
    pub async fn hold_sub_permits(&self) -> tokio::sync::OwnedSemaphorePermit {
        let all = u32::try_from(self.sub_permits.available_permits()).expect("the permit count fits u32");
        self.sub_permits.clone().acquire_many_owned(all).await.expect("the hub never closes its semaphore")
    }

    /// What the queries of `sub` do now.
    #[must_use]
    pub fn sub_queries(&self) -> SubQueries {
        SubQueries {
            waiting: self.counters.sub_waiting.load(Ordering::Relaxed),
            running: self.counters.sub_running.load(Ordering::Relaxed),
            peak: self.counters.sub_peak.load(Ordering::Relaxed),
            queued_commits: self.counters.queued_commits.load(Ordering::Relaxed),
            peak_frames_per_send: self.counters.peak_frames_per_send.load(Ordering::Relaxed),
        }
    }

    /// Takes every free permit of the change-feed queries and holds them until the guard is dropped: when
    /// no feed query runs, no feed query starts meanwhile. A test hook, to saturate the feed deterministically.
    #[cfg(feature = "test-support")]
    pub async fn hold_feed_permits(&self) -> tokio::sync::OwnedSemaphorePermit {
        let all = u32::try_from(self.feed_permits.available_permits()).expect("the permit count fits u32");
        self.feed_permits.clone().acquire_many_owned(all).await.expect("the hub never closes its semaphore")
    }

    /// Takes every free permit of the re-runs of live aggregates and holds them until the guard is dropped: no
    /// re-run starts its query meanwhile. A test hook, to make the re-runs wait deterministically.
    #[cfg(feature = "test-support")]
    pub async fn hold_aggregate_permits(&self) -> tokio::sync::OwnedSemaphorePermit {
        let all = u32::try_from(self.aggregate_permits.available_permits()).expect("the permit count fits u32");
        self.aggregate_permits.clone().acquire_many_owned(all).await.expect("the hub never closes its semaphore")
    }

    /// For `ferrobase_data::Options`. It runs on the writer thread and never waits: a connection
    /// whose channel is full is removed and its socket closed, so the client reconnects and takes new
    /// snapshots. A connection that has gone is removed too.
    #[must_use = "the callback does nothing until it is put in the database options"]
    pub fn on_commit(&self) -> Box<dyn Fn(Arc<Commit>) + Send> {
        let connections = self.connections.clone();
        let counters = self.counters.clone();
        Box::new(move |commit| {
            counters.latest_commit.fetch_max(commit.seq, Ordering::Relaxed);
            locked(&connections).retain(|_, feed| match feed.commits.try_send(commit.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_) | TrySendError::Closed(_)) => false,
            });
        })
    }

    /// Gives the hub the database it reads and writes, and the schema version that `ready` reports. The
    /// schema is read from the database. The caller computes `schema_version` after the migrations ran.
    ///
    /// # Panics
    ///
    /// When the hub has a database already.
    pub fn attach(self: &Arc<Self>, database: Arc<Database>, schema_version: String) {
        assert!(self.database.set(database).is_ok(), "a hub takes one database");
        // `set` of the database succeeded, so this is the first call: the cell is empty.
        let _ = self.schema_version.set(schema_version);
    }

    /// What the change feed of dependent subscriptions did so far.
    #[must_use]
    pub fn feed_counts(&self) -> FeedCounts {
        FeedCounts {
            skipped_commits: self.counters.skipped_commits.load(Ordering::Relaxed),
            ahead_reads: self.counters.ahead_reads.load(Ordering::Relaxed),
            partly_ahead_reads: self.counters.partly_ahead_reads.load(Ordering::Relaxed),
        }
    }

    /// What the re-runs of live aggregates do now. A test seam.
    #[must_use]
    pub fn aggregate_reruns(&self) -> AggregateReruns {
        AggregateReruns {
            waiting: self.counters.rerun_waiting.load(Ordering::Relaxed),
            running: self.counters.rerun_running.load(Ordering::Relaxed),
        }
    }

    /// The live aggregate queries that ran since the hub started (not the snapshots). A test seam.
    #[must_use]
    pub fn aggregate_queries(&self) -> u64 {
        self.counters.aggregate_queries.load(Ordering::Relaxed)
    }

    /// Resolves when no aggregate of any connection is dirty or running. A test seam.
    ///
    /// An aggregate is dirty from the commit that changes it to the end of its next query; a query runs
    /// only while its aggregate is dirty. A commit that a connection has not read from its channel yet has
    /// made nothing dirty: wait for the commit's `commit` frame first.
    pub async fn aggregates_settled(&self) {
        loop {
            let notified = self.counters.settled.notified();
            let mut notified = std::pin::pin!(notified);
            // Registered before the count is read, so a wake between the read and the wait is not lost.
            notified.as_mut().enable();
            if self.counters.unsettled_aggregates.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    /// The number of connections that receive commits: those after `hello` that the hub has not dropped.
    #[must_use]
    pub fn connection_count(&self) -> usize {
        locked(&self.connections).len()
    }

    fn next_connection_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn register(self: &Arc<Self>, id: u64) -> (Registration, FeedReceiver) {
        let (commits, commits_receiver) = mpsc::channel(self.limits.commit_buffer);
        let (closer, closed) = oneshot::channel();
        locked(&self.connections).insert(id, Feed { commits, _closer: closer });
        (Registration { connections: self.connections.clone(), id }, FeedReceiver { commits: commits_receiver, closed })
    }
}

/// Removes the connection from the hub on every way out of its task.
#[must_use = "dropping the registration removes the connection from the hub"]
struct Registration {
    connections: Connections,
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        locked(&self.connections).remove(&self.id);
    }
}

/// The WebSocket endpoint at `/ws`. Attach the database to the hub before a client connects.
pub fn router(hub: Arc<Hub>) -> Router {
    Router::new().route("/ws", get(upgrade)).with_state(hub)
}

/// Browsers do not apply the same-origin policy to WebSockets, so without this check any web page
/// that a developer opens could connect to the local server (which has no authentication yet) and
/// read and write its data. A request with no `Origin` header comes from a client that is not a browser
/// (a native app, a script): it is let in, as the same-origin policy is a browser's. An `Origin` is let in
/// when it is a local one (`origin_allowed`) or one of the hub's allowed origins; else the answer is 403.
///
/// A socket over the total limit gets 503 before it is upgraded. The frame size is set here, on the
/// WebSocket layer: it checks a frame's length from its header and refuses a larger one before it reads it.
///
/// The server makes the WebSocket itself (the handshake of RFC 6455, section 4.2) and keeps the raw
/// socket under it, so that after a frame over the limit it can send the close frame and then read and
/// drop the rest of that frame (`drain`): a socket closed with unread bytes is reset, and a reset can lose
/// the close frame on the client.
async fn upgrade(State(hub): State<Arc<Hub>>, mut request: Request) -> Response {
    if request.method() != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let headers = request.headers();
    if !is_websocket_request(headers) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // RFC 6455, section 4.4: a version that the server does not serve gets 426 and the version it serves.
    if headers.get(header::SEC_WEBSOCKET_VERSION).is_none_or(|version| version.as_bytes() != b"13") {
        return (StatusCode::UPGRADE_REQUIRED, [(header::SEC_WEBSOCKET_VERSION, "13")]).into_response();
    }
    let Some(key) = headers.get(header::SEC_WEBSOCKET_KEY).filter(|key| is_websocket_key(key.as_bytes())).cloned() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if let Some(origin) = headers.get(header::ORIGIN)
        && !origin.to_str().is_ok_and(|origin| origin_allowed(origin) || hub.allowed_origins.iter().any(|allowed| allowed.matches(origin)))
    {
        tracing::debug!(code = "origin_refused", "an upgrade is refused");
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(on_upgrade) = request.extensions_mut().remove::<hyper::upgrade::OnUpgrade>() else {
        return StatusCode::UPGRADE_REQUIRED.into_response();
    };
    let Some(slot) = hub.admit_socket() else {
        tracing::debug!(max = hub.limits.max_connections, code = "too_many_connections", "an upgrade is refused");
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let id = hub.next_connection_id();
    let span = tracing::debug_span!("connection", id, user.id = Empty, protocol = Empty, bundle.id = Empty, client.schema_version = Empty);
    let max = hub.limits.max_frame_bytes;
    let config = WebSocketConfig::default().max_message_size(Some(max)).max_frame_size(Some(max));
    tokio::spawn(
        async move {
            match on_upgrade.await {
                Ok(upgraded) => {
                    let socket = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config)).await;
                    serve(socket, hub, id, slot).await;
                }
                Err(failure) => tracing::debug!(error = %failure, "the upgrade failed"),
            }
        }
        .instrument(span),
    );
    let accept = derive_accept_key(key.as_bytes());
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// True for a `Sec-WebSocket-Key`: 16 bytes in base64, so 22 characters of the base64 alphabet and `==`,
/// with the unused low bits of the last character zero (RFC 6455, section 4.1).
fn is_websocket_key(key: &[u8]) -> bool {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let Some((body, padding)) = key.split_at_checked(22) else { return false };
    let value = |byte: &u8| ALPHABET.iter().position(|letter| letter == byte);
    key.len() == 24
        && padding == b"=="
        && body.iter().all(|byte| value(byte).is_some())
        && body.last().and_then(value).is_some_and(|last| last % 16 == 0)
}

/// True for the headers of a WebSocket upgrade: `Connection` has the token `upgrade` and `Upgrade` has the
/// token `websocket` (case does not count). The version and the key are checked apart.
fn is_websocket_request(headers: &HeaderMap) -> bool {
    let has_token = |name: header::HeaderName, token: &str| {
        headers
            .get_all(name)
            .iter()
            .any(|value| value.to_str().is_ok_and(|value| value.split(',').any(|part| part.trim().eq_ignore_ascii_case(token))))
    };
    has_token(header::CONNECTION, "upgrade") && has_token(header::UPGRADE, "websocket")
}

/// True for an `http(s)` origin whose host is exactly `localhost`, `127.0.0.1` or `[::1]`, with an optional port.
fn origin_allowed(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://")) else {
        return false;
    };
    let (host, rest) = match authority.strip_prefix('[') {
        Some(inner) => match inner.split_once(']') {
            Some((host, rest)) => (format!("[{host}]"), rest),
            None => return false,
        },
        None => match authority.find(':') {
            Some(index) => (authority[..index].to_string(), &authority[index..]),
            None => (authority.to_string(), ""),
        },
    };
    let port_ok = rest.is_empty() || rest.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    port_ok && matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]")
}

/// How a subscription follows the commits.
enum Tracking {
    /// A collection whose read rule has no `exists`: `event_for` decides each change in memory with the
    /// collection's read rule (a pure one) and this filter: the client's filter AND the range of the
    /// window's end value (`effective_filter`; the filter alone without a window or for an open window),
    /// MASKED for the collection's field read rules (`Collection::masked_filter`), so that it never sees a
    /// hidden value: a hidden first-term value is null in the range, as in the SQL of the snapshot.
    InMemory { masked_filter: Option<Expr> },
    /// A dependent collection: the rows are queried again after each commit that can change them.
    /// `sent` holds the id of each row that the client holds, with the `fingerprint` of the row as
    /// sent; `MAX_SNAPSHOT_ROWS` bounds it.
    Queried { sent: BTreeMap<RowId, u64> },
}

struct Subscription {
    collection: CollectionName,
    /// The client's filter as it came. `Database::query` and `query_ids` mask it themselves.
    filter: Option<Expr>,
    /// The window of an ordered subscription: its order and the end that its snapshot fixed. The queried
    /// path passes it to `Database::query_window` and `query_window_ids`, apart from the client's filter.
    window: Option<Window>,
    /// The rows of the snapshot (or of the delta), counted against `MAX_CONNECTION_ROWS` while the subscription lives.
    rows: usize,
    tracking: Tracking,
    /// The client's rows for this subscription include every commit up to this sequence number, so a
    /// commit at or below it is skipped. It starts at the number of the snapshot or the delta. For a queried subscription
    /// it moves to the number of the state that a full query read (which can be past the commit being
    /// handled); after an id query it moves to the commit being handled only, because that query read
    /// the later state for the changed ids alone (see `follow`).
    synced_seq: u64,
}

/// The order part of a `sub`, as it came.
struct Order {
    terms: Option<Vec<OrderTerm>>,
    limit: Option<usize>,
    until: Option<UntilValue>,
}

impl Order {
    /// The terms and the extent of an ordered `sub`, or `None` for a `sub` with no order. The data layer
    /// checks the terms, the limit's range and the end value's kind (`Collection::check_order`).
    ///
    /// # Errors
    ///
    /// The message of `invalid_order` for a `limit` or an `until` without `orderBy`, and for both together.
    fn extent(self) -> Result<Option<(Vec<OrderTerm>, Extent)>, &'static str> {
        match (self.terms, self.limit, self.until) {
            (None, None, None) => Ok(None),
            (None, Some(_), _) => Err("limit needs orderBy"),
            (None, None, Some(_)) => Err("until needs orderBy"),
            (Some(_), Some(_), Some(_)) => Err("a sub has limit or until, not both"),
            (Some(terms), Some(limit), None) => Ok(Some((terms, Extent::Limit(limit)))),
            (Some(terms), None, Some(until)) => Ok(Some((terms, Extent::Until(until.value)))),
            (Some(terms), None, None) => Ok(Some((terms, Extent::All))),
        }
    }
}

/// The answer to a `sub`, before its frame.
enum Answer {
    /// The rows at `seq`; the window that the snapshot fixed, for an ordered `sub`.
    Snapshot { rows: Vec<Row>, seq: u64, window: Option<Window> },
    /// What changed after `since`; the window that the `sub` gave, for an ordered `sub`.
    Delta { since: u64, delta: Delta, window: Option<Window> },
}

/// The window of an ordered `sub` whose end the `sub` gives, for a delta: `Some(None)` for a `sub` with no
/// order, `Some(Some(window))` for an `until` or an open window, and `None` for a `limit`: its end comes
/// from the rows of now, which can differ from the window that the client held, so it takes a snapshot.
fn known_window(ordered: Option<&(Vec<OrderTerm>, Extent)>) -> Option<Option<Window>> {
    match ordered {
        None => Some(None),
        Some((terms, Extent::All)) => Some(Some(Window { order: terms.clone(), end: WindowEnd::Open })),
        Some((terms, Extent::Until(value))) => Some(Some(Window { order: terms.clone(), end: WindowEnd::Until(value.clone()) })),
        Some((_, Extent::Limit(_))) => None,
    }
}

/// What the query of a `sub` reads.
struct SubQuery {
    collection: CollectionName,
    filter: Option<Expr>,
    ordered: Option<(Vec<OrderTerm>, Extent)>,
    /// The client's number, for the log.
    since: Option<u64>,
    /// The number to give a delta from: the client's, on a resumed connection, for a collection that is not dependent.
    resume_from: Option<u64>,
    dependent: bool,
}

/// The query of a `sub`, on a blocking thread: a delta from `resume_from` when the server can give one,
/// else a snapshot (an ordered window for an ordered `sub`).
fn answer_sub(database: &Database, user: &User, query: SubQuery) -> Result<Answer, QueryError> {
    let SubQuery { collection, filter, ordered, since, resume_from, dependent } = query;
    let (collection, filter) = (&collection, filter.as_ref());
    if let Some(since) = resume_from {
        match known_window(ordered.as_ref()) {
            Some(window) => {
                let resume = match &window {
                    None => database.query_delta(user, collection, filter, since)?,
                    Some(window) => database.query_window_delta(user, collection, filter, window, since)?,
                };
                match resume {
                    Resume::Delta(delta) => return Ok(Answer::Delta { since, delta, window }),
                    Resume::Refused(refusal) => {
                        Span::current().record("no_delta", refusal.reason());
                    }
                }
            }
            None => {
                Span::current().record("no_delta", "limit");
            }
        }
    } else if since.is_some() {
        Span::current().record("no_delta", if dependent { "dependent" } else { "not_resumed" });
    }
    // An ordered sub reads its window (the end value, then the rows, in one read transaction); the
    // end value is checked there against the first term's field.
    match ordered {
        None => database.query(user, collection, filter).map(|snapshot| Answer::Snapshot {
            rows: snapshot.rows,
            seq: snapshot.seq,
            window: None,
        }),
        Some((terms, extent)) => database.query_ordered(user, collection, filter, &terms, &extent).map(|snapshot| Answer::Snapshot {
            rows: snapshot.rows,
            seq: snapshot.seq,
            window: Some(Window { order: terms, end: snapshot.end }),
        }),
    }
}

/// What a commit asks of a queried subscription.
enum Requery {
    /// A dependency changed: query the whole subscription.
    Full,
    /// Only rows of the subscribed collection changed: query these ids.
    Ids(BTreeSet<RowId>),
}

/// A query of the change feed that failed. For `storage` the connection closes; for any other code the
/// subscription ends with an `error` frame of this code.
struct Ended {
    code: &'static str,
    message: String,
}

/// The state after `hello`.
struct Session {
    /// The id and role, read from `users` once, at `hello`. The session keeps this role until the
    /// connection ends: a change of the user's role reaches a new connection only. Part 1c
    /// (authentication) closes or refreshes the sessions of a user whose role changes.
    user: User,
    /// The highest commit number that this connection has seen or that `ready` covered.
    last_commit: u64,
    /// The `resumed` of `ready`: the `hello`'s `resume` was this session's fingerprint (the same
    /// database, schema version, user and role). When it is false, the server ignores every `since`.
    resumed: bool,
    /// The protocol version of the `hello`: what the server may send, and what it accepts, on this connection.
    protocol: u32,
    subscriptions: BTreeMap<String, Subscription>,
    /// The live aggregates. An id is in `subscriptions` or here, never in both. Each counts against
    /// `MAX_SUBSCRIPTIONS` with the subscriptions, and against `MAX_AGGREGATES`.
    aggregates: BTreeMap<String, LiveAggregate>,
    /// The sum of `Subscription::rows` over `subscriptions`: at most `MAX_CONNECTION_ROWS`.
    rows: usize,
    _registration: Registration,
    /// The place of this connection in its user's limit.
    _user_slot: UserSlot,
}

impl Session {
    /// Removes a subscription or an aggregate, and frees its count of rows and its places.
    fn remove(&mut self, id: &str) {
        if let Some(subscription) = self.subscriptions.remove(id) {
            self.rows = self.rows.saturating_sub(subscription.rows);
        }
        self.aggregates.remove(id);
    }

    /// What holds `id` (a subscription or an aggregate), or `None` when the id is free.
    fn holder(&self, id: &str) -> Option<&'static str> {
        if self.subscriptions.contains_key(id) {
            Some("subscription")
        } else if self.aggregates.contains_key(id) {
            Some("aggregate")
        } else {
            None
        }
    }

    /// The places that `MAX_SUBSCRIPTIONS` counts: the subscriptions and the aggregates.
    fn live(&self) -> usize {
        self.subscriptions.len() + self.aggregates.len()
    }
}

/// The key of a group: the values of the group fields. A group field is never a real or json, so the key
/// holds null, bool, int and text; `Ord` puts them in that order, and a real by `total_cmp` (it never
/// occurs), so that a key is a key of a map.
#[derive(Debug, Clone)]
struct GroupKey(Vec<Scalar>);

impl GroupKey {
    fn rank(value: &Scalar) -> u8 {
        match value {
            Scalar::Null => 0,
            Scalar::Bool(_) => 1,
            Scalar::Int(_) => 2,
            Scalar::Real(_) => 3,
            Scalar::Text(_) => 4,
        }
    }

    fn compare(left: &Scalar, right: &Scalar) -> std::cmp::Ordering {
        match (left, right) {
            (Scalar::Bool(left), Scalar::Bool(right)) => left.cmp(right),
            (Scalar::Int(left), Scalar::Int(right)) => left.cmp(right),
            (Scalar::Real(left), Scalar::Real(right)) => left.total_cmp(right),
            (Scalar::Text(left), Scalar::Text(right)) => left.as_bytes().cmp(right.as_bytes()),
            _ => Self::rank(left).cmp(&Self::rank(right)),
        }
    }
}

impl PartialEq for GroupKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for GroupKey {}

impl PartialOrd for GroupKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for GroupKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .iter()
            .zip(&other.0)
            .map(|(left, right)| Self::compare(left, right))
            .find(|order| order.is_ne())
            .unwrap_or_else(|| self.0.len().cmp(&other.0.len()))
    }
}

/// A live aggregate of a connection: what it asked for and what the client holds, so that the next query
/// can send the difference (the groups are the client's collection: key to values).
struct LiveAggregate {
    collection: CollectionName,
    /// The client's filter as it came; `Database::query_aggregate` masks it itself.
    filter: Option<Expr>,
    /// The request that the data layer accepted.
    query: AggregateQuery,
    /// The groups that the client holds: the key of each, with its values by measure name. At most
    /// `ferrobase_data::MAX_GROUPS`, which the query enforces.
    groups: BTreeMap<GroupKey, BTreeMap<String, Scalar>>,
    /// The `seq` of the read transaction that gave `groups`. A commit at or below it needs no new query.
    synced_seq: u64,
    /// A commit above `synced_seq` changed the collection or a dependency of its read rule: the next turn of
    /// the loop after `last_run + Limits::aggregate_interval` queries the aggregate again. Set and cleared
    /// only through `mark_dirty` and `clear_dirty`, which keep the hub's count of dirty aggregates.
    dirty: bool,
    /// When the last query of the aggregate (the snapshot, or a later run) ended.
    last_run: tokio::time::Instant,
    /// The hub's counters: the count of dirty aggregates.
    counters: Arc<Counters>,
}

impl LiveAggregate {
    fn mark_dirty(&mut self) {
        if !self.dirty {
            self.dirty = true;
            self.counters.aggregate_dirty();
        }
    }

    fn clear_dirty(&mut self) {
        if self.dirty {
            self.dirty = false;
            self.counters.aggregate_settled();
        }
    }

    /// When the aggregate is due to run again: `None` when it is not dirty, or when the time is past the
    /// clock's range (it never runs then).
    fn due(&self, interval: std::time::Duration) -> Option<tokio::time::Instant> {
        if self.dirty { self.last_run.checked_add(interval) } else { None }
    }
}

impl Drop for LiveAggregate {
    /// An aggregate that ends dirty (`unsub`, an error, the end of the connection) leaves the count.
    fn drop(&mut self) {
        self.clear_dirty();
    }
}

/// A client frame that came while the connection was busy, kept in arrival order.
enum QueuedFrame {
    Text(String),
    /// A binary frame: it is refused (`invalid_message`) in its turn.
    Binary,
}

/// The query that runs (or waits for its permit) while the connection keeps reading: one slot, taken by a
/// `sub`, by an `agg`, or by the re-run of a live aggregate.
enum PendingQuery {
    // Boxed: one slot of the connection, so the enum stays small.
    Sub(Box<PendingSub>),
    Agg(Box<PendingAgg>),
    Rerun(Box<PendingRerun>),
}

impl PendingQuery {
    /// The kind of the query, for the log.
    fn kind(&self) -> &'static str {
        match self {
            PendingQuery::Sub(_) => "sub",
            PendingQuery::Agg(_) => "agg",
            PendingQuery::Rerun(_) => "rerun",
        }
    }
}

/// The re-run of a dirty live aggregate, with what `Connection::finish_rerun` needs: the aggregate's id.
struct PendingRerun {
    id: String,
    span: Span,
    work: std::pin::Pin<Box<dyn std::future::Future<Output = AggResult> + Send>>,
}

/// The query of a `sub`, with what `Connection::finish_sub` needs to answer it.
struct PendingSub {
    id: String,
    collection: CollectionName,
    filter: Option<Expr>,
    definition: ferrobase_data::Collection,
    dependent: bool,
    span: Span,
    work: std::pin::Pin<Box<dyn std::future::Future<Output = SubResult> + Send>>,
}

/// The query of an `agg`, with what `Connection::finish_agg` needs to answer it.
struct PendingAgg {
    id: String,
    collection: CollectionName,
    filter: Option<Expr>,
    query: AggregateQuery,
    span: Span,
    work: std::pin::Pin<Box<dyn std::future::Future<Output = AggResult> + Send>>,
}

/// What a query that waits for a permit gives: `None` when the permits are closed, else the blocking
/// task's result.
type QueryOutcome<T> = Option<Result<T, tokio::task::JoinError>>;

/// What the query of a `sub` gives.
type SubResult = QueryOutcome<Result<Answer, QueryError>>;

/// What the query of an `agg` gives.
type AggResult = QueryOutcome<Result<AggregateSnapshot, QueryError>>;

/// The result of the pending query, of the kind of the pending slot.
enum QueryResult {
    Sub(SubResult),
    Agg(AggResult),
    Rerun(AggResult),
}

/// Ends when the pending query has its result; pending for ever when there is none.
async fn pending_result(pending: &mut Option<PendingQuery>) -> QueryResult {
    match pending {
        Some(PendingQuery::Sub(pending)) => QueryResult::Sub(pending.work.as_mut().await),
        Some(PendingQuery::Agg(pending)) => QueryResult::Agg(pending.work.as_mut().await),
        Some(PendingQuery::Rerun(pending)) => QueryResult::Rerun(pending.work.as_mut().await),
        None => std::future::pending().await,
    }
}

/// The work of a pending query of a connection: it takes a permit of `permits` (a tokio semaphore, which is
/// fair, so a query that finds none waits in the order of arrival), then runs `run` on a blocking thread.
/// The permit moves into the blocking task, so it is held exactly while the query runs, also when the
/// connection's task ends meanwhile. `counts` names the counters of its kind: the queries of `sub` and
/// `agg` take `SUB_QUERY_PERMITS` and count in `Hub::sub_queries`; the re-runs of live aggregates take
/// `AGGREGATE_QUERY_PERMITS` and count in `Hub::aggregate_reruns`.
fn permitted_query<T: Send + 'static>(
    counters: &Arc<Counters>,
    permits: &Arc<Semaphore>,
    counts: QueryCounts,
    span: Span,
    run: impl FnOnce() -> T + Send + 'static,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = QueryOutcome<T>> + Send>> {
    let (counters, permits) = (counters.clone(), permits.clone());
    let work = async move {
        let waiting = Tally::new(&counters, counts.waiting);
        let permit = permits.acquire_owned().await.ok()?;
        drop(waiting);
        Some(
            blocking(move || {
                let _permit = permit;
                let _running = Tally::new(&counters, counts.running);
                (counts.peak)(&counters).fetch_max((counts.running)(&counters).load(Ordering::Relaxed), Ordering::Relaxed);
                run()
            })
            .await,
        )
    };
    Box::pin(work.instrument(span))
}

struct Connection {
    id: u64,
    hub: Arc<Hub>,
    session: Option<Session>,
    /// Set by `hello`; the task loop takes it.
    new_commits: Option<FeedReceiver>,
    /// The channel of the hub's commits for this connection, after `hello`.
    commits: Option<mpsc::Receiver<Arc<Commit>>>,
    /// The commits that came while a pending query (`sub`, `agg` or re-run) waited for its permit or its query, and those that came while
    /// the queue was not empty, in order. They are handled one at a time after the answer, before the
    /// queued frames of the client. At most `commit_buffer * QUEUE_FACTOR`.
    queued: VecDeque<Arc<Commit>>,
    /// The `sub`, `agg` or aggregate re-run whose permit or query the connection waits for.
    pending: Option<PendingQuery>,
    /// The client frames (other than `ping`) that came while the connection was busy, in order. At most
    /// `rate_burst` of them; then the task stops reading the socket until they are handled.
    queued_frames: VecDeque<QueuedFrame>,
    /// Set when a change-feed query fails with a storage error: the task closes the socket and sends
    /// nothing more, so that the client reconnects and takes new snapshots.
    closing: bool,
    /// Set when the task must send a close frame with this code and reason after its frames, and then end.
    close_with: Option<(u16, &'static str)>,
    /// The message bucket of this connection.
    bucket: TokenBucket,
    /// The zero of the bucket's clock: the bucket gets the time since the connection began.
    began: std::time::Instant,
}

fn error(code: &str, message: impl Into<String>, id: Option<String>) -> ServerMessage {
    ServerMessage::Error { code: code.to_string(), message: message.into(), id, supported: None }
}

/// Runs blocking database work on tokio's blocking pool, in the current span, so that its events
/// (and the writer thread's, which takes the span on) keep the connection's context.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, tokio::task::JoinError> {
    let span = Span::current();
    tokio::task::spawn_blocking(move || span.in_scope(work)).await
}

/// The longest part of a user id that an error message shows.
const SHOWN_ID_LIMIT: usize = 64;

/// A user id as an error message shows it: cut to `SHOWN_ID_LIMIT` characters, control characters replaced.
fn shown(id: &str) -> String {
    let mut text: String = id.chars().take(SHOWN_ID_LIMIT).map(|c| if c.is_control() { '?' } else { c }).collect();
    if id.chars().nth(SHOWN_ID_LIMIT).is_some() {
        text.push_str("...");
    }
    text
}

/// The user of a `hello`: the id, and the role that `users` holds for it; `None` when `users` has no
/// row for the id. The read is a query as that user: the rule of `users` lets a user read the row of
/// that user, so the row is there exactly when the user exists. A schema with no `users` collection
/// knows no user.
///
/// The query runs before the role is known, as a user with an empty role. That is safe ONLY while the
/// core read rule of `users` does not name `user.role`: today it names `user.id` only (core defines it,
/// and no app can change it), and an empty role matches no role, because a role is never empty. A core
/// `users` read rule that names the role would make this lookup return no row, and every `hello` would
/// get `unknown_user`. The protocol test `a_sub_to_users_gives_the_row_of_the_caller_only_with_the_role`
/// guards this. A row whose `role` is not text (the schema makes it
/// `TEXT NOT NULL`) is a storage error.
async fn find_user(database: &Arc<Database>, user_id: &UserId) -> Result<Option<User>, String> {
    let users = CollectionName::parse("users").map_err(|failure| failure.to_string())?;
    if !database.schema().collections.contains_key(&users) {
        return Ok(None);
    }
    let (database, lookup) = (database.clone(), User { id: user_id.clone(), role: String::new() });
    let snapshot = match blocking(move || database.query(&lookup, &users, None)).await {
        Ok(Ok(snapshot)) => snapshot,
        Ok(Err(failure)) => return Err(failure.to_string()),
        Err(failure) => return Err(failure.to_string()),
    };
    let Some(mut row) = snapshot.rows.into_iter().next() else { return Ok(None) };
    match row.remove("role") {
        Some(Value::Text(role)) => Ok(Some(User { id: user_id.clone(), role })),
        _ => Err("the users row of this user has no text role".to_string()),
    }
}

/// The refusal of a `sub` that would take its connection past `MAX_CONNECTION_ROWS`; nothing is kept.
fn too_many_connection_rows(id: String) -> Vec<ServerMessage> {
    let message = format!("the subscriptions of a connection hold at most {MAX_CONNECTION_ROWS} snapshot rows; send unsub for one first");
    record_failure("too_many_rows", &message);
    vec![error("too_many_rows", message, Some(id))]
}

/// Records a failure's code on the current span and logs it once: a storage error or a failed task
/// is an error; any other code is the client's mistake or a rule, which is normal.
fn record_failure(code: &str, message: &str) {
    Span::current().record("code", code);
    if code == "storage" {
        tracing::error!(error = %message, "storage error");
    } else {
        tracing::debug!(code, "refused");
    }
}

impl Connection {
    fn database(&self) -> Result<Arc<Database>, ServerMessage> {
        self.hub.database.get().cloned().ok_or_else(|| error("storage", "the server has no database", None))
    }

    /// Takes one token of the connection's message bucket; false when it has none.
    fn take_token(&mut self) -> bool {
        self.bucket.try_take(self.began.elapsed())
    }

    /// The refusal of a message over the rate: a `writeResult` for a write, else an `error`, with the id
    /// of the message when it has one. The connection stays open.
    fn refuse_rate(&self, text: &str) -> ServerMessage {
        tracing::debug!(code = "rate_limited", "refused");
        rate_limited(text)
    }

    async fn on_text(&mut self, text: &str) -> Vec<ServerMessage> {
        // The version of a first `hello` decides before the strict parse: a newer client's `hello` may
        // have fields that this version does not know. A second `hello` goes to the strict parse.
        if self.session.is_none() {
            match hello_protocol(text) {
                Some(HelloProtocol::Invalid) => return self.refuse_protocol("a protocol that is not a version number".into()),
                Some(HelloProtocol::Version(protocol)) if !(MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&protocol) => {
                    return self.refuse_protocol(format!("protocol {protocol}"));
                }
                Some(HelloProtocol::Version(_)) | None => {}
            }
        }
        let message = match serde_json::from_str::<ClientMessage>(text) {
            Ok(message) => message,
            Err(parse_error) => {
                // The position only: the error text can quote the frame, which may hold user data.
                tracing::debug!(line = parse_error.line(), column = parse_error.column(), "a frame does not parse");
                // A frame that does not parse is a message: it takes a token, as it costs the server a reply.
                if !self.take_token() {
                    return vec![self.refuse_rate(text)];
                }
                return vec![parse_failure(text, &parse_error)];
            }
        };
        // After `hello`, `unsub` and `ping` are never refused: a client can always lower its load and show
        // that it is alive. Before `hello` every message takes a token, so a refused frame is never free work.
        let free = self.session.is_some() && matches!(message, ClientMessage::Unsub { .. } | ClientMessage::Ping {});
        if !free && !self.take_token() {
            return vec![self.refuse_rate(text)];
        }
        if let ClientMessage::Sub { id, .. } | ClientMessage::Agg { id, .. } | ClientMessage::Unsub { id } | ClientMessage::Write { id, .. } =
            &message
            && id.len() > MAX_ID_BYTES
        {
            record_failure("invalid_message", "an id that is too long");
            return vec![error("invalid_message", format!("an id has at most {MAX_ID_BYTES} bytes"), None)];
        }
        if self.session.is_none() && !matches!(message, ClientMessage::Hello { .. }) {
            let id = match &message {
                ClientMessage::Sub { id, .. }
                | ClientMessage::Agg { id, .. }
                | ClientMessage::Unsub { id }
                | ClientMessage::Write { id, .. } => Some(id.clone()),
                ClientMessage::Hello { .. } | ClientMessage::Ping {} => None,
            };
            return vec![error("not_ready", "send hello first", id)];
        }
        match message {
            ClientMessage::Hello { protocol, user_id, bundle_id, schema_version, resume } => {
                let span = Span::current();
                span.record("protocol", protocol);
                // For the log only; a client's text is cut and cleaned, as a user id is.
                if let Some(bundle_id) = &bundle_id {
                    span.record("bundle.id", shown(bundle_id));
                }
                if let Some(schema_version) = &schema_version {
                    span.record("client.schema_version", shown(schema_version));
                }
                self.hello(protocol, user_id, resume).await
            }
            ClientMessage::Sub { id, collection, r#where, order_by, limit, until, since } => {
                // The until value is never logged; only the number of terms and whether there is a limit.
                let terms = order_by.as_ref().map_or(0, Vec::len);
                let span = tracing::debug_span!(
                    "sub",
                    id = %id,
                    collection = %collection,
                    terms,
                    limit = limit.is_some(),
                    since = since,
                    answer = Empty,
                    no_delta = Empty,
                    open = Empty,
                    rows = Empty,
                    deletes = Empty,
                    seq = Empty,
                    code = Empty
                );
                let order = Order { terms: order_by, limit, until };
                // A refusal answers at once; a query becomes the pending `sub`, which the task loop waits for.
                span.in_scope(|| self.subscribe(id, collection, r#where, order, since, span.clone()))
            }
            ClientMessage::Agg { id, collection, r#where, group_by, measures } => {
                // Only the sizes are logged: the filter and the names are the client's text.
                let span = tracing::debug_span!(
                    "agg",
                    id = %id,
                    collection = %collection,
                    group_fields = group_by.as_ref().map_or(0, Vec::len),
                    measures = measures.len(),
                    groups = Empty,
                    seq = Empty,
                    code = Empty
                );
                span.in_scope(|| {
                    self.aggregate(
                        id,
                        collection,
                        r#where,
                        AggregateQuery { group_by: group_by.unwrap_or_default(), measures },
                        span.clone(),
                    )
                })
            }
            ClientMessage::Ping {} => vec![ServerMessage::Pong],
            ClientMessage::Unsub { id } => {
                if let Some(session) = self.session.as_mut() {
                    session.remove(&id);
                }
                Vec::new()
            }
            ClientMessage::Write { id, key, ops } => {
                // The key is never logged.
                let span = tracing::debug_span!("write", id = %id, ops = ops.len(), seq = Empty, code = Empty);
                self.write(id, key, ops).instrument(span).await
            }
        }
    }

    /// The connection joins the hub before it reads the sequence number, so no commit can fall in
    /// between. `ready` carries that number S; every `commit` after it has a number above S, in
    /// rising order, because the commits with a number of S or lower are dropped.
    ///
    /// The protocol version is checked first, before the user: a client that this server cannot serve
    /// learns that, and the server reads nothing for it. The socket closes after the refusal.
    async fn hello(&mut self, protocol: u32, user_id: UserId, resume: Option<String>) -> Vec<ServerMessage> {
        if self.session.is_some() {
            return vec![error("invalid_message", "hello was sent already", None)];
        }
        if !(MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&protocol) {
            return self.refuse_protocol(format!("protocol {protocol}"));
        }
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![message],
        };
        let Some(schema_version) = self.hub.schema_version.get().cloned() else {
            return vec![error("storage", "the server has no schema version", None)];
        };
        let user = match find_user(&database, &user_id).await {
            Ok(Some(user)) => user,
            Ok(None) => {
                tracing::debug!(user.id = %user_id, code = "unknown_user", "refused");
                // The client stops at this error; the socket has nothing more to do.
                self.close_with = Some((CLOSE_UNKNOWN_USER, "unknown_user"));
                return vec![error("unknown_user", format!("unknown user \"{}\"", shown(user_id.as_str())), None)];
            }
            Err(message) => {
                tracing::error!(error = %message, "cannot look up the user");
                return vec![error("storage", message, None)];
            }
        };
        let Some(user_slot) = self.hub.admit_user(&user.id) else {
            let max = self.hub.limits.max_connections_per_user;
            tracing::debug!(user.id = %user_id, max, code = "too_many_connections", "refused");
            self.close_with = Some((CLOSE_TRY_AGAIN, "too_many_connections"));
            return vec![error("too_many_connections", format!("a user holds at most {max} connections"), None)];
        };
        let (registration, commits) = self.hub.register(self.id);
        let read = blocking(move || Ok::<_, QueryError>((database.seq()?, database.database_id()?))).await;
        let (seq, database_id) = match read {
            Ok(Ok(read)) => read,
            Ok(Err(failure)) => {
                tracing::error!(error = %failure, "cannot read the sequence number");
                return vec![error("storage", failure.to_string(), None)];
            }
            Err(failure) => {
                tracing::error!(error = %failure, "the sequence number task failed");
                return vec![error("storage", failure.to_string(), None)];
            }
        };
        Span::current().record("user.id", user_id.as_str());
        let session = session_fingerprint(database_id, &schema_version, &user);
        let resumed = resume.as_deref() == Some(session.as_str());
        tracing::debug!(seq, resumed, "ready");
        self.session = Some(Session {
            user,
            last_commit: seq,
            resumed,
            protocol,
            subscriptions: BTreeMap::new(),
            aggregates: BTreeMap::new(),
            rows: 0,
            _registration: registration,
            _user_slot: user_slot,
        });
        self.new_commits = Some(commits);
        // `ready` names the version of the `hello`: the connection is answered in it.
        vec![ServerMessage::Ready { protocol, seq, schema_version, session, resumed, limits: self.hub.wire_limits() }]
    }

    /// The refusal of a `hello` whose protocol this server does not serve; the socket closes after it
    /// with [`CLOSE_UNSUPPORTED_PROTOCOL`]. `sent` says what the client sent, and holds no text of the client.
    fn refuse_protocol(&mut self, sent: String) -> Vec<ServerMessage> {
        tracing::debug!(sent = %sent, code = "unsupported_protocol", "refused");
        self.close_with = Some((CLOSE_UNSUPPORTED_PROTOCOL, "unsupported_protocol"));
        vec![ServerMessage::Error {
            code: "unsupported_protocol".into(),
            message: format!("this server speaks protocol {MIN_PROTOCOL_VERSION} to {PROTOCOL_VERSION}; the client sent {sent}"),
            id: None,
            supported: Some(Supported { min: MIN_PROTOCOL_VERSION, max: PROTOCOL_VERSION }),
        }]
    }

    /// Validates a `sub` and answers it with a `snapshot`, or with a `delta` from `since` (spec section 8).
    ///
    /// A delta is tried only when the connection is resumed, the collection is not dependent, and the
    /// window's end is known from the `sub` (an `until`, or an open window); `Database::query_delta`
    /// refuses the rest (`since` below the horizon or above the current number, too many entries). Each
    /// other case takes the snapshot path, as a `sub` with no `since`. So a dependent subscription always
    /// builds its `sent` map from a snapshot.
    fn subscribe(
        &mut self,
        id: String,
        address: String,
        filter: Option<serde_json::Value>,
        order: Order,
        since: Option<u64>,
        span: Span,
    ) -> Vec<ServerMessage> {
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![message],
        };
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        if let Some(holder) = session.holder(&id) {
            let message = format!("{holder} \"{id}\" exists already");
            record_failure("invalid_message", &message);
            return vec![error("invalid_message", message, Some(id))];
        }
        if session.live() >= MAX_SUBSCRIPTIONS {
            let message = format!("a connection holds at most {MAX_SUBSCRIPTIONS} subscriptions; send unsub for one first");
            record_failure("too_many_subscriptions", &message);
            return vec![error("too_many_subscriptions", message, Some(id))];
        }
        // A connection at its row limit is refused before any query runs.
        if session.rows >= MAX_CONNECTION_ROWS {
            return too_many_connection_rows(id);
        }
        let unknown = |message: String| {
            record_failure("unknown_collection", &message);
            vec![error("unknown_collection", message, Some(id.clone()))]
        };
        let collection = match collection_name(&address) {
            Ok(collection) => collection,
            Err(failure) => return unknown(failure.to_string()),
        };
        let Some(definition) = database.schema().collections.get(&collection) else {
            return unknown(format!("unknown collection \"{collection}\""));
        };
        let filter = match filter.map(serde_json::from_value::<Expr>).transpose() {
            Ok(filter) => filter,
            Err(failure) => {
                let message = format!("invalid filter: {failure}");
                record_failure("invalid_expression", &message);
                return vec![error("invalid_expression", message, Some(id))];
            }
        };
        let ordered = match order.extent() {
            Ok(ordered) => ordered,
            Err(message) => {
                record_failure("invalid_order", message);
                return vec![error("invalid_order", message, Some(id))];
            }
        };
        let dependent = database.schema().is_dependent(&collection);
        let definition = definition.clone();
        let user = session.user.clone();
        // `since` is a claim of the client: it is used only on a resumed connection, and the delta is
        // computed for this session's user and the rules of now.
        let resume_from = since.filter(|_| session.resumed && !dependent);
        let query = SubQuery { collection: collection.clone(), filter: filter.clone(), ordered, since, resume_from, dependent };
        // The query takes a permit first (`SUB_QUERY_PERMITS`); the task loop waits for the permit and the
        // query and keeps reading the socket and the commits meanwhile.
        let work = permitted_query(&self.hub.counters, &self.hub.sub_permits, SUB_COUNTS, span.clone(), move || {
            answer_sub(&database, &user, query)
        });
        self.pending = Some(PendingQuery::Sub(Box::new(PendingSub { id, collection, filter, definition, dependent, span, work })));
        Vec::new()
    }

    /// Validates an `agg` and starts its query: the `aggSnapshot` comes from `finish_agg`. The query is a
    /// read like that of a `sub`: it takes a message token (the caller did), waits for a permit of
    /// `SUB_QUERY_PERMITS` and runs on a blocking thread, as the one pending query of the connection
    /// (`PendingQuery`). It runs for the session's user, whatever the message says.
    ///
    /// A refusal answers at once and keeps nothing. The request is checked in the data layer: the checks
    /// that need no read (the fields, the kinds, the names) run here; the filter is checked with the query.
    fn aggregate(
        &mut self,
        id: String,
        address: String,
        filter: Option<serde_json::Value>,
        query: AggregateQuery,
        span: Span,
    ) -> Vec<ServerMessage> {
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![message],
        };
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        if session.protocol < AGGREGATE_PROTOCOL {
            let message = format!("agg needs protocol {AGGREGATE_PROTOCOL}");
            record_failure("invalid_message", &message);
            return vec![error("invalid_message", message, Some(id))];
        }
        if let Some(holder) = session.holder(&id) {
            let message = format!("{holder} \"{id}\" exists already");
            record_failure("invalid_message", &message);
            return vec![error("invalid_message", message, Some(id))];
        }
        if session.live() >= MAX_SUBSCRIPTIONS {
            let message = format!("a connection holds at most {MAX_SUBSCRIPTIONS} subscriptions; send unsub for one first");
            record_failure("too_many_subscriptions", &message);
            return vec![error("too_many_subscriptions", message, Some(id))];
        }
        if session.aggregates.len() >= MAX_AGGREGATES {
            let message = format!("a connection holds at most {MAX_AGGREGATES} aggregates; send unsub for one first");
            record_failure("too_many_aggregates", &message);
            return vec![error("too_many_aggregates", message, Some(id))];
        }
        let unknown = |message: String| {
            record_failure("unknown_collection", &message);
            vec![error("unknown_collection", message, Some(id.clone()))]
        };
        let collection = match collection_name(&address) {
            Ok(collection) => collection,
            Err(failure) => return unknown(failure.to_string()),
        };
        let Some(definition) = database.schema().collections.get(&collection) else {
            return unknown(format!("unknown collection \"{collection}\""));
        };
        let filter = match filter.map(serde_json::from_value::<Expr>).transpose() {
            Ok(filter) => filter,
            Err(failure) => {
                let message = format!("invalid filter: {failure}");
                record_failure("invalid_expression", &message);
                return vec![error("invalid_expression", message, Some(id))];
            }
        };
        if let Err(failure) = definition.check_aggregate(&query) {
            let failure = QueryError::InvalidAggregate(failure);
            let message = failure.to_string();
            record_failure(failure.code(), &message);
            return vec![error(failure.code(), message, Some(id))];
        }
        let user = session.user.clone();
        let (run_collection, run_filter, run_query) = (collection.clone(), filter.clone(), query.clone());
        let work = permitted_query(&self.hub.counters, &self.hub.sub_permits, SUB_COUNTS, span.clone(), move || {
            database.query_aggregate(&user, &run_collection, run_filter.as_ref(), &run_query)
        });
        self.pending = Some(PendingQuery::Agg(Box::new(PendingAgg { id, collection, filter, query, span, work })));
        Vec::new()
    }

    /// Answers the pending `agg` with the result of its query: the `aggSnapshot` frame, or the error. A
    /// snapshot makes the aggregate live: the connection keeps the request, the groups and the `seq`.
    fn finish_agg(&mut self, pending: PendingAgg, result: AggResult) -> Vec<ServerMessage> {
        let PendingAgg { id, collection, filter, query, span, .. } = pending;
        let _entered = span.enter();
        let Some(answer) = result else {
            return vec![error("storage", "the permits of the sub queries are closed", Some(id))];
        };
        let snapshot = match answer {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(failure)) => {
                let (code, message) = (failure.code(), failure.to_string());
                record_failure(code, &message);
                return vec![error(code, message, Some(id))];
            }
            Err(failure) => {
                record_failure("storage", &failure.to_string());
                return vec![error("storage", failure.to_string(), Some(id))];
            }
        };
        let span = Span::current();
        span.record("groups", snapshot.groups.len());
        span.record("seq", snapshot.seq);
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let AggregateSnapshot { groups, seq } = snapshot;
        let held = groups.iter().map(|group| (GroupKey(group.key.clone()), group.values.clone())).collect();
        let live = LiveAggregate {
            collection,
            filter,
            query,
            groups: held,
            synced_seq: seq,
            dirty: false,
            last_run: tokio::time::Instant::now(),
            counters: self.hub.counters.clone(),
        };
        // Sizes and names only: the filter, the group keys and the values are the client's and the rows' data.
        tracing::debug!(
            collection = %live.collection,
            group_fields = live.query.group_by.len(),
            measures = live.query.measures.len(),
            filtered = live.filter.is_some(),
            groups = live.groups.len(),
            synced_seq = live.synced_seq,
            "an aggregate is live"
        );
        session.aggregates.insert(id.clone(), live);
        vec![ServerMessage::AggSnapshot { agg: id, seq, groups }]
    }

    /// Answers the pending `sub` with the result of its query: the `snapshot` or `delta` frame, or the error.
    fn finish_sub(&mut self, pending: PendingSub, result: SubResult) -> Vec<ServerMessage> {
        let PendingSub { id, collection, filter, definition, dependent, span, .. } = pending;
        let _entered = span.enter();
        let Some(answer) = result else {
            return vec![error("storage", "the permits of the sub queries are closed", Some(id))];
        };
        let answer = match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(failure)) => {
                let (code, message) = (failure.code(), failure.to_string());
                record_failure(code, &message);
                return vec![error(code, message, Some(id))];
            }
            Err(failure) => {
                record_failure("storage", &failure.to_string());
                return vec![error("storage", failure.to_string(), Some(id))];
            }
        };
        let (rows, seq, window) = match &answer {
            Answer::Snapshot { rows, seq, window } => (rows, *seq, window),
            Answer::Delta { delta, window, .. } => (&delta.rows, delta.seq, window),
        };
        let span = Span::current();
        span.record("answer", if matches!(answer, Answer::Delta { .. }) { "delta" } else { "snapshot" });
        span.record("rows", rows.len());
        span.record("seq", seq);
        if let Answer::Delta { delta, .. } = &answer {
            span.record("deletes", delta.deletes.len());
        }
        if let Some(window) = window {
            span.record("open", window.end == WindowEnd::Open);
        }
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        // The server does not know which rows the client holds: a delta counts its rows, as a snapshot does.
        if session.rows.saturating_add(rows.len()) > MAX_CONNECTION_ROWS {
            return too_many_connection_rows(id);
        }
        let count = rows.len();
        // The query projected the rows for the user, and refused a filter or an order on a field that the
        // user can read in no row.
        let tracking = if dependent {
            // A rule with exists is never evaluated in memory: the feed queries the rows again. A
            // dependent collection never takes a delta (`resume_from` is none for it, and `query_delta`
            // refuses it), so `sent` always holds exactly the rows of a snapshot.
            Tracking::Queried { sent: rows.iter().map(|row| (id_of(row), fingerprint(&definition, row))).collect() }
        } else {
            // The live window is the filter AND the range of the end value, masked: the same condition
            // as the SQL of the snapshot.
            let live = match &window {
                Some(window) => effective_filter(filter.as_ref(), &window.order, &window.end),
                None => filter.clone(),
            };
            Tracking::InMemory { masked_filter: live.as_ref().map(|live| definition.masked_filter(live)) }
        };
        session.rows += count;
        let (frame, window) = match answer {
            Answer::Snapshot { rows, seq, window } => {
                let until = match &window {
                    Some(Window { end: WindowEnd::Until(value), .. }) => Some(UntilValue { value: value.clone() }),
                    _ => None,
                };
                (ServerMessage::Snapshot { sub: id.clone(), rows, seq, until }, window)
            }
            Answer::Delta { since, delta, window } => {
                (ServerMessage::Delta { sub: id.clone(), since, seq: delta.seq, rows: delta.rows, deletes: delta.deletes }, window)
            }
        };
        // After a delta as after a snapshot, the feed continues from its number: commits at or below it are skipped.
        session.subscriptions.insert(id, Subscription { collection, filter, window, rows: count, tracking, synced_seq: seq });
        vec![frame]
    }

    /// True while the connection waits for a pending query (`sub`, `agg` or re-run) or has queued work: then a commit and a client frame
    /// (other than `ping`) wait in the queues, so that they are handled in arrival order after the answer.
    fn busy(&self) -> bool {
        self.pending.is_some() || !self.queued.is_empty() || !self.queued_frames.is_empty()
    }

    /// Puts a commit at the end of `queued`. Past its bound the connection closes with `fell_behind`.
    fn queue_commit(&mut self, commit: Arc<Commit>) {
        let bound = self.hub.limits.commit_buffer.saturating_mul(QUEUE_FACTOR);
        if self.queued.len() >= bound {
            log_dropped(bound);
            self.close_with = Some((CLOSE_TRY_AGAIN, "fell_behind"));
            return;
        }
        self.queued.push_back(commit);
        self.hub.counters.queued_commits.fetch_add(1, Ordering::Relaxed);
    }

    /// The first queued commit, when no `sub` is pending.
    fn next_queued_commit(&mut self) -> Option<Arc<Commit>> {
        if self.pending.is_some() {
            return None;
        }
        let commit = self.queued.pop_front()?;
        self.hub.counters.queued_commits.fetch_sub(1, Ordering::Relaxed);
        Some(commit)
    }

    /// The first queued client frame, when no `sub` is pending and no commit is queued.
    fn next_queued_frame(&mut self) -> Option<QueuedFrame> {
        if self.pending.is_some() || !self.queued.is_empty() {
            return None;
        }
        self.queued_frames.pop_front()
    }

    /// A text frame that came while the connection was busy: a `ping` after `hello` is answered at once
    /// (it is never refused, and the client counts the socket dead without an answer); every other frame
    /// waits in `queued_frames`, in order.
    fn on_busy_text(&mut self, text: &str) -> Vec<ServerMessage> {
        if self.session.is_some() && matches!(serde_json::from_str::<ClientMessage>(text), Ok(ClientMessage::Ping {})) {
            return vec![ServerMessage::Pong];
        }
        self.queued_frames.push_back(QueuedFrame::Text(text.to_string()));
        Vec::new()
    }

    /// Drops what the queues hold, when the connection ends.
    fn clear_queues(&mut self) {
        let dropped = std::mem::take(&mut self.queued).len();
        self.hub.counters.queued_commits.fetch_sub(dropped, Ordering::Relaxed);
        self.queued_frames.clear();
        self.pending = None;
    }

    /// Refuses a key that does not fit; else writes under the key, so that a write sent again (after a
    /// reconnect) applies once: the answer to a repeat is the stored one, with the original `seq`.
    async fn write(&mut self, id: String, key: String, ops: Vec<crate::protocol::WriteOp>) -> Vec<ServerMessage> {
        let key = match WriteKey::parse(&key) {
            Ok(key) => key,
            Err(failure) => {
                let message = failure.to_string();
                record_failure("invalid_message", &message);
                return vec![ServerMessage::WriteResult {
                    id,
                    ok: false,
                    seq: None,
                    error: Some(ErrorBody { code: "invalid_message".into(), message }),
                }];
            }
        };
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![message],
        };
        let Some(session) = self.session.as_ref() else { return Vec::new() };
        let user = session.user.clone();
        let ops = match ops.into_iter().map(Op::try_from).collect::<Result<Vec<Op>, _>>() {
            Ok(ops) => ops,
            Err(failure) => {
                let message = failure.to_string();
                record_failure("unknown_collection", &message);
                return vec![ServerMessage::WriteResult {
                    id,
                    ok: false,
                    seq: None,
                    error: Some(ErrorBody { code: "unknown_collection".into(), message }),
                }];
            }
        };
        let result = blocking(move || database.write_keyed(&user, &key, ops)).await;
        let (code, message) = match result {
            Ok(Ok(seq)) => {
                Span::current().record("seq", seq);
                return vec![ServerMessage::WriteResult { id, ok: true, seq: Some(seq), error: None }];
            }
            Ok(Err(failure)) => (failure.code(), failure.to_string()),
            Err(failure) => ("storage", failure.to_string()),
        };
        record_failure(code, &message);
        vec![ServerMessage::WriteResult { id, ok: false, seq: None, error: Some(ErrorBody { code: code.into(), message }) }]
    }

    /// The changes of the commit for each subscription, then the `commit` marker. A queried
    /// subscription whose query has too many rows ends: it gets an `error` frame with its id, before the
    /// marker. A query that fails with a storage error (or whose task fails) sets `closing` and gives
    /// no frame: a transient failure heals when the client reconnects.
    async fn on_commit(&mut self, commit: &Commit) -> Vec<ServerMessage> {
        let database = self.hub.database.get().cloned();
        let hub = self.hub.clone();
        let (Some(session), Some(database)) = (self.session.as_mut(), database) else { return Vec::new() };
        if commit.seq <= session.last_commit {
            return Vec::new();
        }
        let touched: BTreeSet<&CollectionName> = commit.changes.iter().map(|change| &change.collection).collect();
        // The collections whose read rule reads a touched collection: their subscriptions need a full
        // query. Only a connection with a queried subscription needs them.
        // The same set marks the aggregates of those collections dirty.
        let queried = session.subscriptions.values().any(|subscription| matches!(subscription.tracking, Tracking::Queried { .. }));
        let affected: BTreeSet<CollectionName> = if queried || !session.aggregates.is_empty() {
            touched.iter().flat_map(|collection| database.schema().dependents_of(collection)).collect()
        } else {
            BTreeSet::new()
        };
        let Session { user, subscriptions, aggregates, .. } = &mut *session;
        // No query here: an aggregate that the commit can change becomes dirty, and the task loop runs it
        // when its interval has passed. A commit that its last query read already changes nothing.
        for aggregate in aggregates.values_mut() {
            if commit.seq > aggregate.synced_seq && (touched.contains(&aggregate.collection) || affected.contains(&aggregate.collection)) {
                aggregate.mark_dirty();
            }
        }
        let mut out = Vec::new();
        let mut ended = Vec::new();
        for (id, subscription) in subscriptions.iter_mut() {
            if commit.seq <= subscription.synced_seq {
                if matches!(subscription.tracking, Tracking::Queried { .. }) {
                    hub.counters.skipped_commits.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
            // The schema does not change while the server runs, and `subscribe` found the collection in it.
            let Some(definition) = database.schema().collections.get(&subscription.collection) else { continue };
            match &mut subscription.tracking {
                Tracking::InMemory { masked_filter } => {
                    for change in commit.changes.iter().filter(|change| change.collection == subscription.collection) {
                        let Some((event, row, row_id)) = event_for(definition, masked_filter.as_ref(), user, change) else {
                            continue;
                        };
                        let id_for_delete = (event == Event::Delete).then_some(row_id);
                        out.push(ServerMessage::Change { sub: id.clone(), seq: commit.seq, event, row, id: id_for_delete });
                    }
                }
                Tracking::Queried { sent } => {
                    let requery = if affected.contains(&subscription.collection) {
                        Requery::Full
                    } else if touched.contains(&subscription.collection) {
                        Requery::Ids(changed_ids(commit, &subscription.collection).into_iter().collect())
                    } else {
                        // Nothing that the rows read changed: they are those of this commit too.
                        subscription.synced_seq = commit.seq;
                        continue;
                    };
                    let query = Query {
                        database: &database,
                        user,
                        collection: &subscription.collection,
                        filter: subscription.filter.as_ref(),
                        window: subscription.window.as_ref(),
                        counters: &hub.counters,
                        permits: &hub.feed_permits,
                    };
                    match follow(query, id, commit.seq, sent, requery, &mut out).await {
                        Ok(seq) => subscription.synced_seq = seq,
                        Err(Ended { code: "storage", .. }) => {
                            self.closing = true;
                            return Vec::new();
                        }
                        Err(failure) => ended.push((id.clone(), failure)),
                    }
                }
            }
        }
        for (id, Ended { code, message }) in ended {
            session.remove(&id);
            out.push(error(code, message, Some(id)));
        }
        out.push(ServerMessage::Commit { seq: commit.seq });
        session.last_commit = commit.seq;
        out
    }

    /// The time at which the first dirty aggregate is due to run again, or `None` when no aggregate is dirty.
    fn next_aggregate_run(&self) -> Option<tokio::time::Instant> {
        let interval = self.hub.limits.aggregate_interval;
        self.session.as_ref()?.aggregates.values().filter_map(|aggregate| aggregate.due(interval)).min()
    }

    /// Starts the re-run of the dirty aggregate that is due first (spec section 8.5) as the connection's
    /// pending query: it waits for a permit of `AGGREGATE_QUERY_PERMITS` and runs on a blocking thread while the
    /// task loop keeps reading (a `ping` is answered; commits and other frames wait in the queues). The task
    /// loop calls it only when the connection is not busy, so one query of the connection is pending at a time.
    fn start_rerun(&mut self) {
        let now = tokio::time::Instant::now();
        let interval = self.hub.limits.aggregate_interval;
        let Some(session) = self.session.as_ref() else {
            // No session holds no aggregate, so the timer never fires for one.
            tracing::error!("an aggregate re-run is due on a connection with no session");
            return;
        };
        let Some(database) = self.hub.database.get().cloned() else {
            // A session exists only after `hello` found the database: this does not occur. The connection
            // closes, so that the timer does not fire again at once for the same aggregate.
            tracing::error!("an aggregate re-run is due on a hub with no database; the connection closes");
            self.closing = true;
            return;
        };
        let Some((due, id, aggregate)) = session
            .aggregates
            .iter()
            .filter_map(|(id, aggregate)| aggregate.due(interval).map(|due| (due, id, aggregate)))
            .min_by_key(|(due, ..)| *due)
        else {
            tracing::debug!("the timer fired, but no aggregate is dirty");
            return;
        };
        if due > now {
            // The timer fired before the time of the earliest dirty aggregate (tokio's timer does not do
            // this). The aggregate is skipped now; the loop's timer waits for `due` again, which is in the
            // future, so the timer does not fire again at once for it.
            tracing::warn!(id = %id, "an aggregate re-run is not due yet; it waits for its time");
            return;
        }
        let id = id.clone();
        let span = tracing::debug_span!("aggregate", id = %id, collection = %aggregate.collection, seq = Empty, code = Empty);
        let (user, collection, filter, query) =
            (session.user.clone(), aggregate.collection.clone(), aggregate.filter.clone(), aggregate.query.clone());
        let counters = self.hub.counters.clone();
        let work = permitted_query(&self.hub.counters, &self.hub.aggregate_permits, RERUN_COUNTS, span.clone(), move || {
            counters.aggregate_queries.fetch_add(1, Ordering::Relaxed);
            database.query_aggregate(&user, &collection, filter.as_ref(), &query)
        });
        self.pending = Some(PendingQuery::Rerun(Box::new(PendingRerun { id, span, work })));
    }

    /// Answers a re-run: keeps the new groups and gives the `aggChange` of the difference from the groups
    /// that the client holds, or nothing when no group changed. The frame's `seq` is the number of the
    /// query's read transaction, which becomes the aggregate's `synced_seq`. The frame goes out as the answer
    /// of the pending query, before the commits that waited in the queue meanwhile, and so never between a
    /// commit's `change` frames and its `commit` frame.
    ///
    /// The dirty mark is cleared only when the query read every commit that the connection has handled
    /// (`last_commit`). The commits that waited in the queue are handled after the answer: one above the
    /// query's number that can change the aggregate makes it dirty again, so no commit is lost.
    ///
    /// A storage failure (also closed permits or a failed task) sets `closing` and gives no frame, as a
    /// change-feed query does. Any other failure (`too_many_groups`, `aggregate_overflow`) ends the
    /// aggregate: it is removed, and an `error` frame with its id tells the client that its groups are stale.
    fn finish_rerun(&mut self, pending: PendingRerun, result: AggResult) -> Vec<ServerMessage> {
        let PendingRerun { id, span, .. } = pending;
        let _entered = span.enter();
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let last_commit = session.last_commit;
        // The aggregate cannot end while its re-run is pending (an `unsub` waits in the queue).
        let Some(aggregate) = session.aggregates.get_mut(&id) else { return Vec::new() };
        let (code, message) = match result {
            Some(Ok(Ok(snapshot))) => return apply_rerun(aggregate, id, snapshot, last_commit),
            None => ("storage", "the permits of the aggregate re-runs are closed".to_string()),
            Some(Err(failure)) => ("storage", failure.to_string()),
            Some(Ok(Err(failure))) => (failure.code(), failure.to_string()),
        };
        let Ended { code, message } = end_with(&aggregate.collection, "aggregate", code, message);
        Span::current().record("code", code);
        if code == "storage" {
            self.closing = true;
            return Vec::new();
        }
        session.remove(&id);
        vec![error(code, message, Some(id))]
    }
}

/// Keeps the groups of a re-run's query and gives the `aggChange` of the difference from the groups that
/// the client held, or nothing when no group changed; see `Connection::finish_rerun`.
fn apply_rerun(aggregate: &mut LiveAggregate, id: String, snapshot: AggregateSnapshot, last_commit: u64) -> Vec<ServerMessage> {
    let AggregateSnapshot { groups, seq } = snapshot;
    Span::current().record("seq", seq);
    let fresh: BTreeMap<GroupKey, BTreeMap<String, Scalar>> =
        groups.iter().map(|group| (GroupKey(group.key.clone()), group.values.clone())).collect();
    let deletes: Vec<Vec<Scalar>> = aggregate.groups.keys().filter(|key| !fresh.contains_key(*key)).map(|key| key.0.clone()).collect();
    let upserts: Vec<Group> =
        groups.into_iter().filter(|group| aggregate.groups.get(&GroupKey(group.key.clone())) != Some(&group.values)).collect();
    // Sizes and numbers only: the keys and the values are the rows' data.
    tracing::debug!(groups = fresh.len(), upserts = upserts.len(), deletes = deletes.len(), seq, "an aggregate ran");
    aggregate.groups = fresh;
    aggregate.synced_seq = aggregate.synced_seq.max(seq);
    aggregate.last_run = tokio::time::Instant::now();
    if seq >= last_commit {
        aggregate.clear_dirty();
    }
    if upserts.is_empty() && deletes.is_empty() {
        return Vec::new();
    }
    vec![ServerMessage::AggChange { agg: id, seq, upserts, deletes }]
}

/// The subscription that a change-feed query reads.
struct Query<'a> {
    database: &'a Arc<Database>,
    user: &'a User,
    collection: &'a CollectionName,
    filter: Option<&'a Expr>,
    /// The window of an ordered subscription; its range is passed apart from the client's filter.
    window: Option<&'a Window>,
    counters: &'a Counters,
    /// The hub's permits of the change-feed queries.
    permits: &'a Arc<Semaphore>,
}

/// Queries a queried subscription again for commit `seq`, pushes the `change` frames of the difference
/// from `sent` (labelled `seq`) to `out`, and returns the subscription's new `synced_seq`.
///
/// The query runs after the commit and reads the state at a number M >= `seq`. A full query gives every
/// row at M, so the client's rows are then exactly the snapshot at M and the commits up to M can be
/// skipped: it returns M. An id query gives the rows at M of the ids that commit `seq` changed and
/// nothing about the rows that later commits changed, so it returns `seq`: each later commit is then
/// handled for its own ids (its id query finds the same fingerprint and sends nothing for a row that
/// this one sent already), and a later dependency change still makes its full query.
///
/// # Errors
///
/// `Ended` when the query fails, or when the subscription would hold more than `MAX_SNAPSHOT_ROWS`
/// rows (`too_many_rows`; no frame of this diff goes out then). A `storage` failure is also logged; the caller then closes the connection.
async fn follow(
    query: Query<'_>,
    sub: &str,
    seq: u64,
    sent: &mut BTreeMap<RowId, u64>,
    requery: Requery,
    out: &mut Vec<ServerMessage>,
) -> Result<u64, Ended> {
    let (database, user, collection, filter, window) =
        (query.database.clone(), query.user.clone(), query.collection.clone(), query.filter.cloned(), query.window.cloned());
    let (kind, scope) = match requery {
        Requery::Full => ("full", None),
        Requery::Ids(ids) => ("ids", Some(ids)),
    };
    let ids: Option<Vec<RowId>> = scope.as_ref().map(|ids| ids.iter().cloned().collect());
    // The permit moves into the blocking task, so it is held exactly while the query runs, also when
    // the connection's task ends meanwhile.
    let Ok(permit) = query.permits.clone().acquire_owned().await else {
        return Err(end_with(query.collection, kind, "storage", "the change feed's permits are closed".to_string()));
    };
    let result: Result<Result<Snapshot, QueryError>, _> = blocking(move || {
        let _permit = permit;
        match (ids, window) {
            (None, None) => database.query(&user, &collection, filter.as_ref()),
            (Some(ids), None) => database.query_ids(&user, &collection, filter.as_ref(), &ids),
            (None, Some(window)) => database.query_window(&user, &collection, filter.as_ref(), &window),
            (Some(ids), Some(window)) => database.query_window_ids(&user, &collection, filter.as_ref(), &window, &ids),
        }
    })
    .await;
    let snapshot = match result {
        Ok(Ok(snapshot)) => snapshot,
        Ok(Err(failure)) => return Err(end_with(query.collection, kind, failure.code(), failure.to_string())),
        Err(failure) => return Err(end_with(query.collection, kind, "storage", failure.to_string())),
    };
    if snapshot.seq > seq {
        query.counters.ahead_reads.fetch_add(1, Ordering::Relaxed);
        if snapshot.seq < query.counters.latest_commit.load(Ordering::Relaxed) {
            query.counters.partly_ahead_reads.fetch_add(1, Ordering::Relaxed);
        }
    }
    let rows = snapshot.rows.len();
    let mut frames = Vec::new();
    let Some(definition) = query.database.schema().collections.get(query.collection) else {
        return Err(end_with(query.collection, kind, "unknown_collection", format!("unknown collection \"{}\"", query.collection)));
    };
    let counts = diff(definition, sub, seq, sent, snapshot.rows, scope.as_ref(), &mut frames);
    // An id query has no row limit: rows that enter one by one can take the subscription past it.
    if sent.len() > MAX_SNAPSHOT_ROWS {
        let failure = QueryError::TooManyRows { limit: MAX_SNAPSHOT_ROWS };
        return Err(end_with(query.collection, kind, failure.code(), failure.to_string()));
    }
    out.extend(frames);
    tracing::debug!(
        collection = %query.collection,
        kind,
        rows,
        inserts = counts.inserts,
        updates = counts.updates,
        deletes = counts.deletes,
        seq,
        read_seq = snapshot.seq,
        "diff"
    );
    Ok(if scope.is_some() { seq } else { snapshot.seq.max(seq) })
}

/// Logs the end of a queried subscription (names and codes only) and gives its `error` frame's content.
fn end_with(collection: &CollectionName, kind: &str, code: &'static str, message: String) -> Ended {
    if code == "storage" {
        tracing::error!(collection = %collection, kind, code, "a change-feed query failed; the connection closes");
    } else {
        tracing::debug!(collection = %collection, kind, code, "a subscription ends");
    }
    Ended { code, message }
}

async fn next_commit(commits: &mut Option<mpsc::Receiver<Arc<Commit>>>) -> Option<Arc<Commit>> {
    match commits {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// Ends when the hub has dropped the connection.
async fn dropped_by_hub(closed: &mut Option<oneshot::Receiver<()>>) {
    match closed {
        Some(receiver) => {
            let _ = receiver.await;
        }
        None => std::future::pending().await,
    }
}

fn log_dropped(commit_buffer: usize) {
    tracing::warn!(commit_buffer, "closing a connection that fell behind by a full commit buffer; the client reconnects");
}

/// How long the server waits to send a close frame to a client that does not read. A client that does
/// not read gets no close frame, and the socket ends as it is.
const CLOSE_SEND_TIME: std::time::Duration = std::time::Duration::from_millis(500);

/// The WebSocket of one connection, over the raw upgraded socket.
type Socket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

/// How long the server reads and drops the rest of a frame over the limit after its close frame.
const DRAIN_TIME: std::time::Duration = std::time::Duration::from_secs(2);

/// Reads and drops what the client still sends, until it closes the socket or `DRAIN_TIME` passes. After a
/// frame over the limit the WebSocket layer has read only its header; the rest of the frame is read here,
/// a small buffer at a time, and never held. So the socket closes with no unread byte, and the client's
/// send ends normally and it reads the close frame, where an unread byte would reset the socket.
async fn drain(socket: &mut Socket) {
    let deadline = tokio::time::Instant::now() + DRAIN_TIME;
    let mut buffer = [0_u8; 4096];
    while let Ok(Ok(read)) = tokio::time::timeout_at(deadline, socket.get_mut().read(&mut buffer)).await {
        if read == 0 {
            return;
        }
    }
}

/// Sends the close frame of `code` and `reason`; a client that has gone, or does not read, gets none.
async fn close(socket: &mut Socket, code: u16, reason: &'static str) {
    let frame = Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.into() }));
    // A failed send means the client has gone: nothing is left to do.
    let _ = tokio::time::timeout(CLOSE_SEND_TIME, socket.send(frame)).await;
}

/// Sends the messages, one frame each. False when the client has gone or did not take a frame for `patience`.
async fn send_all(socket: &mut Socket, messages: Vec<ServerMessage>, patience: std::time::Duration) -> bool {
    let send = async {
        for message in messages {
            let Ok(text) = serde_json::to_string(&message) else { return false };
            if socket.send(Message::text(text)).await.is_err() {
                return false;
            }
        }
        true
    };
    tokio::time::timeout(patience, send).await.unwrap_or(false)
}

/// True when a receive failed because a frame was larger than the limit.
fn frame_too_large(failure: &tokio_tungstenite::tungstenite::Error) -> bool {
    matches!(failure, tokio_tungstenite::tungstenite::Error::Capacity(_))
}

async fn serve(mut socket: Socket, hub: Arc<Hub>, id: u64, _slot: SocketSlot) {
    tracing::debug!("connection opened");
    let limits = hub.limits.clone();
    let opened = tokio::time::Instant::now();
    let began = std::time::Instant::now();
    let bucket = TokenBucket::new(limits.rate_per_second, limits.rate_burst, began.elapsed());
    let mut connection = Connection {
        id,
        hub,
        session: None,
        new_commits: None,
        commits: None,
        queued: VecDeque::new(),
        pending: None,
        queued_frames: VecDeque::new(),
        closing: false,
        close_with: None,
        bucket,
        began,
    };
    let mut closed = None;
    let commit_buffer = limits.commit_buffer;
    // The client frames that wait while the connection is busy; past it the task stops reading the socket.
    let frame_queue_bound = usize::try_from(limits.rate_burst).unwrap_or(usize::MAX).max(1);
    // The server's own WebSocket ping: a browser answers it with no code of the page, and the pong is a frame.
    let mut pings = tokio::time::interval_at(opened + limits.ping_interval, limits.ping_interval);
    pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_frame = opened;
    loop {
        // A socket with no session must send a valid `hello` within the pre-hello time of its opening,
        // whatever else it sends; after that, the idle time runs from the last frame.
        let (deadline, reason) = match connection.session {
            None => (opened + limits.pre_hello_timeout, "no_hello"),
            Some(_) => (last_frame + limits.idle_timeout, "idle"),
        };
        // The select below takes a ready frame before the time, so a socket that sends frames all the time
        // and no valid `hello` is closed here.
        if connection.session.is_none() && tokio::time::Instant::now() >= deadline {
            tracing::debug!("closing a socket that sent no valid hello in time");
            close(&mut socket, CLOSE_IDLE, reason).await;
            break;
        }
        // Queued work first, one item at a time, so that the frames of one commit go out before the next is
        // handled: the queued commits, then the queued frames of the client.
        let queued_work = if let Some(commit) = connection.next_queued_commit() {
            Some(connection.on_commit(&commit).await)
        } else if let Some(frame) = connection.next_queued_frame() {
            Some(match frame {
                QueuedFrame::Text(text) => connection.on_text(&text).await,
                QueuedFrame::Binary => vec![error("invalid_message", "send text frames", None)],
            })
        } else {
            None
        };
        let busy = connection.busy();
        // The time of the first dirty aggregate's next query; it waits while the connection is busy.
        let aggregate_due = connection.next_aggregate_run();
        let reading = connection.queued_frames.len() < frame_queue_bound;
        // While the frame queue is full the server chose not to read the socket: the idle time does not run
        // against the client then, and starts again from the moment the server reads again.
        if !reading {
            last_frame = tokio::time::Instant::now();
        }
        // Biased, in this order: after a long block (a query, a slow send) a frame of the client and the
        // passed idle time can both be ready, and the frame must win, or a healthy client is closed with 4000.
        let outgoing = if let Some(outgoing) = queued_work {
            outgoing
        } else {
            tokio::select! {
            biased;
            () = dropped_by_hub(&mut closed) => {
                log_dropped(commit_buffer);
                close(&mut socket, CLOSE_TRY_AGAIN, "fell_behind").await;
                break;
            }
            result = pending_result(&mut connection.pending), if connection.pending.is_some() => {
                match (connection.pending.take(), result) {
                    (Some(PendingQuery::Sub(pending)), QueryResult::Sub(result)) => connection.finish_sub(*pending, result),
                    (Some(PendingQuery::Agg(pending)), QueryResult::Agg(result)) => connection.finish_agg(*pending, result),
                    (Some(PendingQuery::Rerun(pending)), QueryResult::Rerun(result)) => connection.finish_rerun(*pending, result),
                    // The result is of the kind of the slot that made it: no other pair occurs. Should one
                    // occur, the pending query is dropped: say so loudly, as its client never gets an answer.
                    (pending, _) => {
                        tracing::error!(slot = pending.as_ref().map(PendingQuery::kind), "a pending query's result does not fit its slot; it is dropped");
                        debug_assert!(pending.is_none(), "a pending query's result does not fit its slot");
                        Vec::new()
                    }
                }
            }
            // Before the socket and the commits: a stream of commits or frames that is always ready must not
            // keep a due aggregate from its re-run. The re-run becomes the pending query; while it is pending
            // the connection is busy, and after its answer the queued commits and frames go first.
            () = tokio::time::sleep_until(aggregate_due.unwrap_or_else(tokio::time::Instant::now)), if aggregate_due.is_some() && !busy => {
                connection.start_rerun();
                Vec::new()
            }
            frame = socket.next(), if reading => {
                last_frame = tokio::time::Instant::now();
                match frame {
                    None | Some(Ok(Message::Close(_))) => break,
                    Some(Err(failure)) => {
                        if frame_too_large(&failure) {
                            tracing::debug!(max = limits.max_frame_bytes, "closing a connection that sent a frame over the limit");
                            close(&mut socket, CLOSE_FRAME_TOO_LARGE, "frame_too_large").await;
                            drain(&mut socket).await;
                        }
                        break;
                    }
                    Some(Ok(Message::Text(text))) if busy => connection.on_busy_text(text.as_str()),
                    Some(Ok(Message::Text(text))) => connection.on_text(text.as_str()).await,
                    Some(Ok(Message::Binary(_))) if busy => {
                        connection.queued_frames.push_back(QueuedFrame::Binary);
                        Vec::new()
                    }
                    Some(Ok(Message::Binary(_))) => vec![error("invalid_message", "send text frames", None)],
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                }
            }
            Some(commit) = next_commit(&mut connection.commits) => {
                if busy {
                    connection.queue_commit(commit);
                    Vec::new()
                } else {
                    connection.on_commit(&commit).await
                }
            }
            _ = pings.tick() => {
                let ping = Message::Ping(Default::default());
                if !matches!(tokio::time::timeout(limits.idle_timeout, socket.send(ping)).await, Ok(Ok(()))) {
                    break;
                }
                continue;
            }
            () = tokio::time::sleep_until(deadline), if reading => {
                tracing::debug!(reason, "closing an idle connection");
                close(&mut socket, CLOSE_IDLE, reason).await;
                break;
            }
            }
        };
        if connection.closing {
            break;
        }
        if let Some(feed) = connection.new_commits.take() {
            connection.commits = Some(feed.commits);
            closed = Some(feed.closed);
        }
        connection.hub.counters.peak_frames_per_send.fetch_max(outgoing.len(), Ordering::Relaxed);
        // The send waits while the client does not read; the hub can drop the connection meanwhile.
        let sent = tokio::select! {
            () = dropped_by_hub(&mut closed) => {
                log_dropped(commit_buffer);
                close(&mut socket, CLOSE_TRY_AGAIN, "fell_behind").await;
                break;
            }
            sent = send_all(&mut socket, outgoing, limits.idle_timeout) => sent,
        };
        if !sent {
            break;
        }
        if let Some((code, reason)) = connection.close_with.take() {
            close(&mut socket, code, reason).await;
            break;
        }
    }
    connection.clear_queues();
    tracing::debug!("connection closed");
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use ferrobase_data::UserId;

    use super::{Hub, origin_allowed};
    use crate::limits::{HubConfig, Limits};

    /// A place of the total limit and one of the user's limit come back on every way out of the task that
    /// holds them: a return, and a panic.
    #[test]
    fn the_counts_return_to_zero_on_a_return_and_on_a_panic() {
        let hub = Hub::with_config(HubConfig {
            limits: Limits { max_connections: 2, max_connections_per_user: 2, ..Limits::default() },
            ..HubConfig::default()
        });
        let alice = UserId::from("alice");
        let (socket, user) = (hub.admit_socket().unwrap(), hub.admit_user(&alice).unwrap());
        assert_eq!((hub.open_sockets(), hub.user_connections(&alice)), (1, 1));
        drop((socket, user));
        assert_eq!((hub.open_sockets(), hub.user_connections(&alice)), (0, 0));

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _socket = hub.admit_socket().unwrap();
            let _user = hub.admit_user(&alice).unwrap();
            assert_eq!((hub.open_sockets(), hub.user_connections(&alice)), (1, 1));
            panic!("the task of a connection panics");
        }));
        assert!(panicked.is_err());
        assert_eq!((hub.open_sockets(), hub.user_connections(&alice)), (0, 0), "a panic gave the places back");
    }

    #[test]
    fn a_place_over_the_limit_is_refused_and_not_counted() {
        let hub = Hub::with_config(HubConfig {
            limits: Limits { max_connections: 1, max_connections_per_user: 1, ..Limits::default() },
            ..HubConfig::default()
        });
        let alice = UserId::from("alice");
        let (_socket, _user) = (hub.admit_socket().unwrap(), hub.admit_user(&alice).unwrap());
        assert!(hub.admit_socket().is_none() && hub.admit_user(&alice).is_none());
        assert_eq!((hub.open_sockets(), hub.user_connections(&alice)), (1, 1));
    }

    #[test]
    fn only_local_origins_are_allowed() {
        for allowed in ["http://localhost:4200", "http://127.0.0.1:5173", "http://[::1]:4200", "http://localhost", "http://LOCALHOST:80"] {
            assert!(origin_allowed(allowed), "{allowed}");
        }
        for refused in [
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "null",
            "",
            "https://example.com",
            "http://localhost@evil.com",
            "http://localhost:80@evil.com",
            "http://evil.com/localhost",
            "http://localhost:abc",
            "ftp://localhost",
        ] {
            assert!(!origin_allowed(refused), "{refused}");
        }
    }
}
