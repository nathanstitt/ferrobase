//! The WebSocket server: one task for each connection, a hub that fans each commit out to them.
//!
//! A connection task handles one thing at a time, in arrival order: a client message or a commit
//! from its channel. While a `sub`, an `agg` or the `add` of a `keys` waits for its permit and its query (one
//! pending slot), the task keeps reading: it answers a `ping` at once, and queues the other client frames and
//! the commits. After the answer it handles the queued commits one at a time (the sequence number of the
//! answer drops what it has already read), then the queued frames. A commit that waits for a permit of the
//! change feed (`CommitWait`) makes the task busy in the same way.
//!
//! A subscription to a dependent collection (a read rule with `exists`) is not decided in memory: after
//! a commit that can change it, the connection task queries its rows again and sends the difference from
//! what it sent before. The queries of one commit run one after the other on one permit of the change feed.
//! The query can read a state after the commit that it handles; the subscription's
//! `synced_seq` then skips the commits that the query has read already (see `Subscription::synced_seq`).
//!
//! A subscription with `expand` keeps no related rows (spec 2b, section 10): its answers (`snapshot`,
//! `delta`, `keyed`) read them with their rows, and after a commit its `insert` frames, and its `update`
//! frames that changed a forward link field, get them from the reads of the prefetch (`prefetch`, spec 2b
//! section 10.3): one read for each set of changed link fields and one for the inserts, in frame order, with
//! one byte budget for the reads and one for the frames of the commit. The prefetch takes a free permit of the
//! feed queries or none: with no free permit the frames go out without `expanded`.
//!
//! A key subscription (a `sub` with `keys`) is a subscription whose filter is "the key field is one of the
//! values of its set" (module `keys`). It follows each commit as any subscription does, with one lookup in its
//! set for each changed row. A `keys` frame changes the set: its `remove` at once, its `add` through the one
//! pending query slot, as a `sub`; the answer is a `keyed`.
//!
//! A live aggregate is not queried in a commit's step either: a commit that can change it only marks it
//! dirty. The task loop waits on a timer for the earliest dirty aggregate whose interval has passed since
//! its last query (`Limits::aggregate_interval`); when the timer fires and no re-run of the connection is in
//! flight, the re-run of that aggregate starts as a future of the loop of its own (`Connection::start_rerun`):
//! commits and client frames are handled as they come meanwhile, as if no re-run ran. Its answer is an
//! `aggChange` when the groups changed, sent between two turns of the loop.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    net::IpAddr,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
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
    AggregateQuery, AggregateSnapshot, Authority, CheckedSearch, Clock, CollectionName, Commit, CommitMark, Database, Delta, ExpandLimits,
    ExpandPlan, Expr, Extent, Json, KeyField, NoServerCode, NodeRows, Op, OrderTerm, QueryError, Resume, ResumeRefusal, Row, RowId,
    RowRule, SearchError, SearchSpec, ServerCode, Snapshot, SystemClock, User, UserId, Value, Window, WindowEnd, WriteError, WriteKey,
    effective_filter, is_ulid, new_ulid, read_condition,
};
use futures_util::{FutureExt, SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::sync::{
    Notify, OwnedSemaphorePermit, Semaphore,
    mpsc::{self, error::TrySendError},
    oneshot, watch,
};
use tokio::task::JoinSet;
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
    aggregates::{LiveAggregate, Rerun, rerun_result},
    auth::{
        AuthRefusal, Authenticator, Binding, CLOSE_AUTH, CLOSE_SESSION_CHANGED, CLOSE_SESSION_ENDED, Identity, Scopes, SessionKind,
        Sockets, UserTag,
    },
    calls::{CallAnswer, CallRequest, Calls, FunctionScope, NoCalls},
    channels::{
        ChannelDef, ChannelQueue, ChannelRule, ChannelService, ChannelSubscription, ChannelTable, NoChannels, PublishState, Published,
        RowCan, RuleRequest, RuleRun, RuleUse,
    },
    expand::{changed_links, expanded, split},
    keys::{FIELD_NAME_MESSAGE, KeySet, Refused, SetLimits, check_lists, field_name_ok, parse_values},
    limits::{AllowedOrigin, HubConfig, Limits, MAX_CHANNEL_KEY_BYTES, TokenBucket},
    matching::{change_id, changed_ids, diff, event_for, event_with, expire_derived, fingerprint, id_of},
    protocol::{
        ClientMessage, ClientPlatform, ErrorBody, Event, HelloProtocol, KeySpec, Limit, MAX_ID_BYTES, MAX_WATCH_NAMES,
        MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, ReadyAuth, ReadyUser, RefusedName, ServerMessage, Supported, UntilValue, WireLimits,
        collection_name, hello_protocol, parse_failure, rate_limited,
    },
    rooms::{Rooms, socket::ConnYjs},
    time::Timer,
};

/// The close code of a connection whose schema version or build is not the current one (ruling 18 of plan 4c), with the
/// reason `generation_changed`. A package operation closes each socket with it, and a `hello` of a stale client gets it.
/// The client does not reconnect: it reloads (web) or checks for an update (native).
pub const CLOSE_GENERATION_CHANGED: u16 = 4005;

/// Says whether a native build is stale (ruling 18): `true` only when `build` is an update id that the OTA store knows
/// on a line of `platform` whose current update id differs. An unknown id gives `false`: the embedded bundle of a store
/// binary has no update id that the store knows.
///
/// The hub calls it on a connection task and on the thread that calls [`Hub::close_stale`], so it must not wait for the
/// database writer.
pub trait BuildCheck: Send + Sync {
    /// See the trait.
    fn stale(&self, platform: ClientPlatform, build: &str) -> bool;
}

/// True for a `build` or a `schemaVersion` that the hub may keep for the life of a socket: absent, or at most
/// `MAX_ID_BYTES` bytes of printable ASCII. The text of a client is bounded before the hub stores it or hands it to a
/// `BuildCheck`.
fn hello_field_ok(field: Option<&str>) -> bool {
    field.is_none_or(|text| text.len() <= MAX_ID_BYTES && text.bytes().all(|byte| (0x20..=0x7e).contains(&byte)))
}

/// What a `hello` said about the build of its client; the hub keeps it for each socket, for [`Hub::close_stale`].
#[derive(Debug, Clone, Default)]
struct HelloFields {
    schema_version: Option<String>,
    build: Option<String>,
    platform: Option<ClientPlatform>,
}

/// The credential of a `hello` as its frame gives it: a `hello` has exactly one of the two (spec 2d section 7.1). Both
/// or neither is `invalid_message`. The share token is never logged, as the token is not.
struct HelloCredential {
    token: Option<String>,
    share: Option<String>,
}

/// The generation that a client must have: the schema version of the server and the client build id of its web files.
#[derive(Clone, PartialEq, Eq)]
struct Generation {
    schema_version: Option<String>,
    /// Empty when the server knows no web build: then no web client is stale by its build.
    web_build: String,
}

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

/// The text that starts the input of the session fingerprint; a change of the fingerprint's input is a new tag.
pub const SESSION_TAG: &[u8] = b"ferrobase-session-3";

/// The session fingerprint of `ready`: the first 16 bytes, as 32 lower-case hex characters, of SHA-256 over
/// the bytes of `"ferrobase-session-3"`, the database id (8 bytes, big endian), then the schema version, the
/// user id, the user's role, the kind of the session (`user`, `api_token`, `impersonation` or `package`), its MFA
/// state (`1` or `0`), and the package and the reason of the session values (empty text for none), each as its length
/// in bytes (8 bytes, big endian) and then its UTF-8 bytes (1c spec section 9.2). The lengths keep the fields apart:
/// no split of the same bytes between two fields gives the same input.
///
/// Two connections get the same fingerprint when the database, the schema version, the user id, the role, the kind,
/// the MFA state, the package and the reason are the same. It is a hash: it holds no input in clear.
#[must_use]
pub fn session_fingerprint(database_id: u64, schema_version: &str, user: &User, kind: SessionKind, mfa: bool) -> String {
    let mut hash = Sha256::new();
    hash.update(SESSION_TAG);
    hash.update(database_id.to_be_bytes());
    let mfa = if mfa { "1" } else { "0" };
    let package = user.session.package.as_deref().unwrap_or_default();
    let reason = user.session.reason.as_deref().unwrap_or_default();
    for field in [schema_version, user.id.as_str(), user.role.as_str(), kind.as_str(), mfa, package, reason] {
        // A usize fits in a u64 on every target that Rust supports.
        hash.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize().iter().take(16).fold(String::with_capacity(32), |mut text, byte| {
        text.push_str(&format!("{byte:02x}"));
        text
    })
}

/// The text that starts the input of the fingerprint of a share connection: not [`SESSION_TAG`], so that no share
/// fingerprint equals the fingerprint of a user's session.
const SHARE_SESSION_TAG: &[u8] = b"ferrobase-share-session-1";

/// The `session` of the `ready` of a share connection (spec 2d section 14.5): as [`session_fingerprint`], over
/// [`SHARE_SESSION_TAG`], the database id, then the schema version, the share collection, the share row id, the
/// document (collection, row id, field) and the role of the credential. It holds no part of the token. A share
/// connection is never resumed: it holds no rows.
fn share_fingerprint(database_id: u64, schema_version: &str, claims: &crate::rooms::share::ShareClaims) -> String {
    let mut hash = Sha256::new();
    hash.update(SHARE_SESSION_TAG);
    hash.update(database_id.to_be_bytes());
    let (share_collection, document_collection) = (claims.share.0.to_string(), claims.document.collection.to_string());
    let role = if claims.edit { "edit" } else { "read" };
    for field in [
        schema_version,
        share_collection.as_str(),
        claims.share.1.as_str(),
        document_collection.as_str(),
        claims.document.record.as_str(),
        claims.document.field.as_str(),
        role,
    ] {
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
/// server keeps no state for them). The rows of an `expanded` do not count: the server keeps nothing of
/// them. A key subscription counts the rows of each of its answers, and a `keys` remove frees the rows of
/// the removed values. A `sub` whose snapshot or delta would take the connection past it gets
/// `too_many_rows` and nothing is kept; a `sub` on a connection that holds the limit already gets it
/// before any query runs. An `unsub`, or a subscription that ends, frees its count.
pub const MAX_CONNECTION_ROWS: usize = 100_000;

/// The most change-feed queries (the queries of dependent subscriptions after a commit) that run at once,
/// over all connections of a hub. They take a permit before their blocking task; writes, `hello`, the
/// snapshot of a `sub` or an `agg` and the re-runs of live aggregates do not (a re-run takes one of
/// `AGGREGATE_QUERY_PERMITS`), so a flood of other queries cannot make a feed query wait, and a flood of feed
/// queries cannot make the others wait for a thread. A commit that waits for a permit keeps its connection
/// reading (`CommitWait`); its later commits and the client's frames wait behind it, so these permits must
/// never wait behind a long scan.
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

/// The own queue of a busy connection (a pending query of a `sub`, an `agg` or a `keys`, or a `commit_wait`)
/// holds at most this many times `COMMIT_BUFFER` commits (see `Connection::queued`); one more closes it with
/// `fell_behind`.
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
    /// The share connections of each share row, by `share:<share row id>` (spec 2d section 14.5; only keys with at least
    /// one). They count against `max_connections_per_user`, apart from the users.
    shares: Mutex<HashMap<String, usize>>,
    #[cfg(feature = "test-support")]
    probe: Probe,
}

impl Slots {
    fn users(&self) -> MutexGuard<'_, HashMap<UserId, usize>> {
        // The map has no invariant that a panic can break half way.
        self.users.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn shares(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        // The map has no invariant that a panic can break half way.
        self.shares.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Tells the tests that wait in `Hub::until` that a count changed; nothing in a release build.
    fn changed(&self) {
        #[cfg(feature = "test-support")]
        self.probe.changed.notify_waiters();
    }
}

/// A test hook: the connection tasks that run, two gates (one just after a close frame is sent, one at the
/// very end of a task), and an event for each change of the counts, so that a test waits for an event and
/// not for a time.
#[cfg(feature = "test-support")]
#[derive(Default)]
struct Probe {
    /// Each task takes a read guard at its end; `Hub::hold_task_ends` holds the write guard.
    gate: Arc<tokio::sync::RwLock<()>>,
    /// Each task takes a read guard just after it sent a close frame; `Hub::hold_closes` holds the write guard.
    closes: Arc<tokio::sync::RwLock<()>>,
    /// Each `hello` takes a read guard between its read of the session and its join of the index;
    /// `Hub::hold_hello_joins` holds the write guard.
    joins: Arc<tokio::sync::RwLock<()>>,
    /// The `hello`s that wait at that gate now.
    at_join: AtomicUsize,
    /// Each client text or binary frame takes a read guard between its read (from the socket or from the queue of
    /// frames) and its handling; `Hub::hold_frame_handles` holds the write guard.
    frames: Arc<tokio::sync::RwLock<()>>,
    /// The client frames that wait at that gate now.
    at_frame: AtomicUsize,
    /// Each read of a frame that the rooms sent to a connection holds a read guard; `Hub::hold_room_frames` holds the
    /// write guard.
    room_frames: Arc<tokio::sync::RwLock<()>>,
    /// Each decision of a channel function rule takes a read guard between its join and its handling;
    /// `Hub::hold_rule_decisions` holds the write guard.
    decisions: Arc<tokio::sync::RwLock<()>>,
    /// Each send of binary frames takes a read guard before it starts; `Hub::hold_binary_sends` holds the write guard.
    binary_sends: Arc<tokio::sync::RwLock<()>>,
    /// The sends that wait at that gate now.
    at_binary_send: AtomicUsize,
    /// The decisions that wait at that gate now.
    at_decision: AtomicUsize,
    /// Each turn takes a read guard after it made its frames (with the channel messages it drained), before it sends
    /// them; `Hub::hold_turn_sends` holds the write guard.
    sends: Arc<tokio::sync::RwLock<()>>,
    /// The turns that wait at that gate now.
    at_send: AtomicUsize,
    /// The tasks that wait at the gate of `Hub::hold_closes` now.
    at_close: AtomicUsize,
    /// The frames that the tasks read after their close frame, while they wait for the client's close frame.
    after_close_reads: AtomicUsize,
    tasks: AtomicUsize,
    changed: tokio::sync::Notify,
}

/// Waits while a test holds the gate of the joins (`Hub::hold_hello_joins`), and counts the wait.
#[cfg(feature = "test-support")]
async fn wait_at_join(hub: &Hub) {
    let probe = &hub.slots.probe;
    probe.at_join.fetch_add(1, Ordering::SeqCst);
    hub.slots.changed();
    drop(probe.joins.read().await);
    probe.at_join.fetch_sub(1, Ordering::SeqCst);
    hub.slots.changed();
}

/// Waits while a test holds the gate of the frames (`Hub::hold_frame_handles`), and counts the wait.
#[cfg(feature = "test-support")]
async fn wait_at_frame(hub: &Hub) {
    let probe = &hub.slots.probe;
    wait_at_gate(hub, &probe.frames, &probe.at_frame).await;
}

/// The next frame that the rooms sent to a connection. With the test hooks it holds a read guard of the gate of
/// `Hub::hold_room_frames` while it waits. The receive is cancel safe, so a frame is never lost when another arm of
/// the select wins.
async fn next_room_frame(hub: &Hub, out: &mut tokio::sync::mpsc::Receiver<crate::rooms::RoomFrame>) -> Option<crate::rooms::RoomFrame> {
    #[cfg(feature = "test-support")]
    let _open = hub.slots.probe.room_frames.read().await;
    #[cfg(not(feature = "test-support"))]
    let _ = hub;
    out.recv().await
}

/// Waits while a test holds the gate of the rule decisions (`Hub::hold_rule_decisions`), and counts the wait.
#[cfg(feature = "test-support")]
async fn wait_at_decision(hub: &Hub) {
    let probe = &hub.slots.probe;
    wait_at_gate(hub, &probe.decisions, &probe.at_decision).await;
}

/// Waits while a test holds the gate of the turn sends (`Hub::hold_turn_sends`), and counts the wait.
#[cfg(feature = "test-support")]
async fn wait_at_send(hub: &Hub) {
    let probe = &hub.slots.probe;
    wait_at_gate(hub, &probe.sends, &probe.at_send).await;
}

/// Waits while a test holds `gate`, with one more in `count` for the time of the wait.
#[cfg(feature = "test-support")]
async fn wait_at_gate(hub: &Hub, gate: &tokio::sync::RwLock<()>, count: &AtomicUsize) {
    count.fetch_add(1, Ordering::SeqCst);
    hub.slots.changed();
    drop(gate.read().await);
    count.fetch_sub(1, Ordering::SeqCst);
    hub.slots.changed();
}

/// One connection task in `Probe::tasks`, from the start of `serve` to its end (also a panic or a dropped future).
#[cfg(feature = "test-support")]
struct LiveTask(Arc<Slots>);

#[cfg(feature = "test-support")]
impl LiveTask {
    fn start(slots: Arc<Slots>) -> LiveTask {
        slots.probe.tasks.fetch_add(1, Ordering::SeqCst);
        slots.changed();
        LiveTask(slots)
    }

    /// Waits while a test holds the gate of the task ends.
    async fn wait_at_end(&self) {
        let _open = self.0.probe.gate.read().await;
    }
}

/// Waits while a test holds the gate after the close frames (`Hub::hold_closes`).
#[cfg(feature = "test-support")]
async fn wait_after_close_frame(hub: &Hub) {
    let probe = &hub.slots.probe;
    probe.at_close.fetch_add(1, Ordering::SeqCst);
    hub.slots.changed();
    drop(probe.closes.read().await);
    probe.at_close.fetch_sub(1, Ordering::SeqCst);
    hub.slots.changed();
}

#[cfg(feature = "test-support")]
impl Drop for LiveTask {
    fn drop(&mut self) {
        self.0.probe.tasks.fetch_sub(1, Ordering::SeqCst);
        self.0.changed();
    }
}

/// One place of the total limit. It is taken at the upgrade and held in the connection's [`Places`].
#[must_use = "dropping the slot gives the place back"]
struct SocketSlot {
    slots: Arc<Slots>,
}

impl Drop for SocketSlot {
    fn drop(&mut self) {
        self.slots.sockets.fetch_sub(1, Ordering::SeqCst);
        self.slots.changed();
    }
}

/// One place of a user's limit. It is taken at a successful `hello` and held in the connection's [`Places`].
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
        drop(users);
        self.slots.changed();
    }
}

/// The place of a share connection in the limit of its share row (`Slots::shares`), given back on drop.
struct ShareSlot {
    slots: Arc<Slots>,
    key: String,
}

impl Drop for ShareSlot {
    fn drop(&mut self) {
        let mut shares = self.slots.shares();
        if let Some(count) = shares.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                shares.remove(&self.key);
            }
        }
        drop(shares);
        self.slots.changed();
    }
}

/// The places of one connection in the limits. They count a connection until the server decides to end
/// it: they are given back (with all else the connection holds, `Connection::release`) before the close
/// frame is sent, and, on a way out with no close frame (the client closed or went away, a send failed),
/// before the socket is dropped. So a client that has read its close frame, or seen the end of its socket,
/// and connects again at once finds its places free. Only the close frame is ordered so: the frames before
/// it (the `error` of a refused `hello`, for example) go out while the places are still held. A socket that
/// still sends its close frame or reads the rest of a frame over the limit (`drain`) does not count here; it
/// holds a place of the closing budget instead (`Hub::close_places`). Each slot is an `Option` taken once,
/// so each place comes back exactly once; a panic or a dropped future gives back what is still held, by
/// the slots' `Drop`.
struct Places {
    socket: Option<SocketSlot>,
    user: Option<UserSlot>,
    share: Option<ShareSlot>,
}

impl Places {
    fn give_back(&mut self) {
        self.user = None;
        self.share = None;
        self.socket = None;
    }
}

/// Why the hub closed a connection (1c spec section 9.4): the close code and its reason text.
#[derive(Debug, Clone, Copy)]
struct HubClose {
    code: u16,
    reason: &'static str,
}

/// The close of an ended session, a disabled or a deleted user, an ended API token, or an expiry.
const END: HubClose = HubClose { code: CLOSE_SESSION_ENDED, reason: "session_ended" };

/// The close of a changed role or MFA state: the client connects again.
const REFRESH: HubClose = HubClose { code: CLOSE_SESSION_CHANGED, reason: "session_changed" };

/// The close of a connection whose token is of a dead pair (G114 R2): the client refreshes.
const INVALID: HubClose = HubClose { code: CLOSE_AUTH, reason: "invalid_token" };

/// The close of a client whose build is not the current generation.
const GENERATION_CHANGED: HubClose = HubClose { code: CLOSE_GENERATION_CHANGED, reason: "generation_changed" };

/// The close at a raise (`Hub::on_raise`): rows changed with no `_seq`. The client connects again and resumes; its number
/// is below the new horizon, so each subscription takes a snapshot.
const RAISED: HubClose = HubClose { code: CLOSE_SERVICE_RESTART, reason: "data_changed" };

/// The reason of the close of `Hub::on_rules` (code 1012): a read rule changed with no operation. The client connects
/// again and takes snapshots.
pub const RULES_CHANGED: &str = "rules_changed";

/// What the hub keeps for one connection.
struct Feed {
    commits: mpsc::Sender<Arc<Commit>>,
    /// Takes the close of a revoke (1c spec section 9.4). Dropped with no value, as when the hub drops a connection
    /// that fell behind, the connection task closes its socket with 1013: a hub that drops a connection must not
    /// leave a client that waits for commits that never come. (`Hub::close_all` reaches each task through its own
    /// watch, `Hub::stop`.)
    closer: oneshot::Sender<HubClose>,
    /// True once the hub has taken the connection out of its index (a revoke, a raise, `Hub::close_all`, a connection
    /// that fell behind, the end of the task). `Index::remove` sets it under the lock of the index, so a task that reads
    /// it after the call that dropped it returned sees the drop. The task reads it before it handles each client frame
    /// and each queued item, before it sends (`HubEnd::now`, `serve`), and before it publishes (`Connection::publish_now`).
    dropped: Arc<AtomicBool>,
    /// The user of the connection and its session or API token, for the index; `None` for a share connection, which no
    /// revoke of a user, a session or a token reaches (spec 2d section 14.5).
    holder: Option<(UserId, Binding)>,
    /// What the `hello` of the connection said about its build, for `Hub::close_stale`.
    hello: HelloFields,
    /// The generation at the join. A `hello` with no `build` and no `schemaVersion` cannot prove that it is current, so
    /// `Hub::close_stale` closes it when the generation is no longer this one.
    joined: Generation,
}

/// The receiving ends of a connection's `Feed`.
struct FeedReceiver {
    commits: mpsc::Receiver<Arc<Commit>>,
    closed: oneshot::Receiver<HubClose>,
    /// `Feed::dropped`.
    dropped: Arc<AtomicBool>,
}

/// The connections that receive commits, and the indexes of 1c spec section 9.4: from a session id, an API token id
/// and a user id to their connections.
#[derive(Default)]
struct Index {
    feeds: HashMap<u64, Feed>,
    by_session: HashMap<String, HashSet<u64>>,
    by_token: HashMap<String, HashSet<u64>>,
    by_user: HashMap<UserId, HashSet<u64>>,
    /// One more at each revoke that went through the index. A `hello` reads it before it reads the session and again
    /// when it joins the index: a change means a revoke came between, and the `hello` reads the session again.
    revokes: u64,
}

/// The close code of a server that starts its backend again: the client connects again and resumes.
pub const CLOSE_SERVICE_RESTART: u16 = 1012;

/// The close code of a server that stops and does not start again ("going away"): the client connects again with its
/// back-off, and resumes when a server is there.
pub const CLOSE_GOING_AWAY: u16 = 1001;

/// Removes `id` from the set of `key` in `map`, and the set when it is empty.
fn unlink<K: std::hash::Hash + Eq>(map: &mut HashMap<K, HashSet<u64>>, key: &K, id: u64) {
    if let Some(set) = map.get_mut(key) {
        set.remove(&id);
        if set.is_empty() {
            map.remove(key);
        }
    }
}

impl Index {
    fn insert(&mut self, id: u64, feed: Feed) {
        if let Some((user, binding)) = &feed.holder {
            match binding {
                Binding::Session { id: session, .. } => {
                    self.by_session.entry(session.clone()).or_default().insert(id);
                }
                Binding::ApiToken(token) => {
                    self.by_token.entry(token.clone()).or_default().insert(id);
                }
            }
            self.by_user.entry(user.clone()).or_default().insert(id);
        }
        self.feeds.insert(id, feed);
    }

    /// Each way out of the index goes through here, under its lock: so each sets the connection's drop flag.
    fn remove(&mut self, id: u64) -> Option<Feed> {
        let feed = self.feeds.remove(&id)?;
        feed.dropped.store(true, Ordering::SeqCst);
        if let Some((user, binding)) = &feed.holder {
            match binding {
                Binding::Session { id: session, .. } => unlink(&mut self.by_session, session, id),
                Binding::ApiToken(token) => unlink(&mut self.by_token, token, id),
            }
            unlink(&mut self.by_user, user, id);
        }
        Some(feed)
    }

    /// Closes the connections `ids` with `close`: each leaves the index at once, so no later commit reaches it, and its
    /// task sends the close frame through the one close function (`close`). Counts a revoke also when no connection
    /// matched: a `hello` that is joining must see it.
    fn close(&mut self, ids: Vec<u64>, close: HubClose) {
        self.revokes += 1;
        for id in ids {
            if let Some(feed) = self.remove(id) {
                // A task that has ended took its receiver with it: nothing is left to close.
                let _ = feed.closer.send(close);
            }
        }
    }
}

type Connections = Arc<Mutex<Index>>;

fn locked(connections: &Connections) -> MutexGuard<'_, Index> {
    // Each step of the index keeps it whole between two steps; a panic cannot break it half way.
    connections.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The ids of `key` in `map`.
fn ids_of<K, Q>(map: &HashMap<K, HashSet<u64>>, key: &Q) -> Vec<u64>
where
    K: std::hash::Hash + Eq + std::borrow::Borrow<Q>,
    Q: std::hash::Hash + Eq + ?Sized,
{
    map.get(key).map_or_default(|set| set.iter().copied().collect())
}

/// The connections of one server and the database they use. Each commit goes to every connection
/// that has sent `hello`.
pub struct Hub {
    connections: Connections,
    pub(crate) limits: Limits,
    allowed_origins: Vec<AllowedOrigin>,
    /// `HubConfig::local_origins`.
    local_origins: bool,
    write_key_retention: std::time::Duration,
    next_id: AtomicU64,
    /// The count that takes the place of the random bytes of a request id (`Hub::request_id`).
    next_request: AtomicU64,
    pub(crate) database: OnceLock<Arc<Database>>,
    /// The generation that a client must have (`set_generation`); first set by `attach`. Held for a read or a swap of
    /// the value only, never across a wait, because `set_generation` runs on the writer thread (ruling 17).
    generation: RwLock<Generation>,
    /// `HubConfig::generation_checks`.
    generation_checks: bool,
    /// The check of native builds, set by `attach_build_check`.
    build_check: RwLock<Option<Arc<dyn BuildCheck>>>,
    /// One more at each `close_generation`. Each connection task watches it, also one with no `hello` yet.
    generation_closes: watch::Sender<u64>,
    /// One more at each `recheck_channel_defs`. Each connection task watches it.
    channel_defs: watch::Sender<u64>,
    /// One more at each read rule change with no operation (`Hub::on_rules`). Each connection task watches it.
    rule_changes: Arc<watch::Sender<u64>>,
    /// One more at each `end_signal_windows` of a test. Each connection task watches it.
    signal_ends: watch::Sender<u64>,
    pub(crate) counters: Arc<Counters>,
    slots: Arc<Slots>,
    /// The permits of the change-feed queries: `FEED_QUERY_PERMITS`, or the count given to `with_limits`.
    feed_permits: Arc<Semaphore>,
    /// The permits of the queries of `sub`: `SUB_QUERY_PERMITS`, or the count given to `with_sub_queries`.
    sub_permits: Arc<Semaphore>,
    /// The permits of the re-runs of live aggregates: `AGGREGATE_QUERY_PERMITS`, or `Limits::aggregate_queries`.
    pub(crate) aggregate_permits: Arc<Semaphore>,
    /// The server code of the app: the guards and hooks of a client batch run on it. `NoServerCode` until
    /// `attach_server_code`.
    /// Shared with the rooms, which read the after-append triggers of it.
    server_code: Arc<RwLock<Arc<dyn ServerCode>>>,
    /// The call service: it finds a function and runs a `call`. `NoCalls` until `attach_calls`.
    calls: RwLock<Arc<dyn Calls>>,
    /// The channel service: it finds a channel and runs its function rules. `NoChannels` until `attach_channels`.
    channels: RwLock<Arc<dyn ChannelService>>,
    /// The channel subscriptions of all connections, by channel and key (plan ruling 16).
    channel_table: Arc<ChannelTable>,
    /// The clock of the channels: the `at` of a `chmsg` and the time of the publish buckets. `SystemClock` until
    /// `attach_clock`.
    clock: RwLock<Arc<dyn Clock>>,
    /// The count of call answers that `call_result` decided (held or queued): a test waits on it.
    #[cfg(feature = "test-support")]
    decided_calls: watch::Sender<usize>,
    /// The closing budget: one permit for each socket that sends its close frame or drains
    /// (`Limits::max_closing_sockets`). A socket that finds none is dropped at once.
    close_places: Arc<Semaphore>,
    /// Who a `hello` token is (1c spec section 9); set once by `attach_authenticator`. A hub with none refuses each
    /// token with `storage`.
    authenticator: OnceLock<Arc<dyn Authenticator>>,
    /// The clock of the authenticator, for a close at `Identity::expires_at`; set with `authenticator`.
    timer: OnceLock<Arc<dyn Timer>>,
    /// The verifier of a `hello` `share` token (spec 2d section 14.5); set once by `attach_share_verifier`. A hub with
    /// none refuses each share token.
    share_verifier: OnceLock<Arc<dyn crate::rooms::share::ShareVerifier>>,
    /// The close code and reason of `close_all`, once it was called. Each connection task watches it, also one
    /// with no `hello` yet. It is set under the lock of `tasks` (no upgrade starts a task after it) and of
    /// `connections` (no `hello` registers after it).
    stop: watch::Sender<Option<(u16, &'static str)>>,
    /// The task of each connection, so that `close_all` can wait for their end. A task that ended is taken out
    /// at the next upgrade.
    tasks: Mutex<JoinSet<()>>,
    /// The Yjs rooms of the hub (plan 2d-3 ruling 24), with the reassembly budget of its connections and its Yjs writer.
    rooms: Arc<Rooms>,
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
pub(crate) struct Counters {
    skipped_commits: AtomicU64,
    ahead_reads: AtomicU64,
    partly_ahead_reads: AtomicU64,
    /// The highest commit number that `on_commit` has seen.
    latest_commit: AtomicU64,
    /// The reads of the prefetch of `change` frames (`FeedCounts::prefetch_queries`).
    prefetch_queries: AtomicU64,
    /// The full change-feed queries (`FeedCounts::full_queries`).
    full_queries: AtomicU64,
    /// The id change-feed queries (`FeedCounts::id_queries`).
    id_queries: AtomicU64,
    /// The commits that wait for a feed permit (`FeedCounts::waiting`).
    feed_waiting: AtomicUsize,
    sub_waiting: AtomicUsize,
    sub_running: AtomicUsize,
    sub_peak: AtomicUsize,
    rerun_waiting: AtomicUsize,
    rerun_running: AtomicUsize,
    rerun_peak: AtomicUsize,
    queued_commits: AtomicUsize,
    peak_frames_per_send: AtomicUsize,
    /// The live aggregate queries that ran (`Hub::aggregate_queries`).
    pub(crate) aggregate_queries: AtomicU64,
    /// The live aggregates of all connections that are dirty now (a query of one runs while it is dirty).
    unsettled_aggregates: AtomicUsize,
    /// Wakes `Hub::aggregates_settled` when `unsettled_aggregates` goes to 0.
    settled: Notify,
}

impl Counters {
    /// Counts one more dirty aggregate.
    pub(crate) fn aggregate_dirty(&self) {
        self.unsettled_aggregates.fetch_add(1, Ordering::SeqCst);
    }

    /// Counts one dirty aggregate less (it ran, or it ended), and wakes the waiters at 0.
    pub(crate) fn aggregate_settled(&self) {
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
pub(crate) struct QueryCounts {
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
pub(crate) const RERUN_COUNTS: QueryCounts = QueryCounts {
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
    /// The reads of related rows for the `change` frames of a commit (spec section 10.3): one
    /// `Database::expand_rows` for each subscription and set of nodes that a commit gave an `expanded` to. A
    /// delete, and an update that changed no forward link field, read none.
    pub prefetch_queries: u64,
    /// The full queries of the change feed: a queried subscription read whole again because a table that its rule
    /// reads changed.
    pub full_queries: u64,
    /// The id queries of the change feed: the rows of a queried subscription that a commit changed, read again.
    pub id_queries: u64,
    /// The commits that wait now for a permit of the change-feed queries, one at most for each connection.
    pub waiting: usize,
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
        let HubConfig { limits, allowed_origins, local_origins, write_key_retention, generation_checks } = config;
        let limits_yjs = limits.yjs.clone();
        let server_code: Arc<RwLock<Arc<dyn ServerCode>>> = Arc::new(RwLock::new(Arc::new(NoServerCode)));
        let rooms = Rooms::new(limits_yjs);
        rooms.attach_code(Arc::downgrade(&server_code));
        Arc::new(Hub {
            connections: Connections::default(),
            feed_permits: Arc::new(Semaphore::new(limits.feed_queries)),
            sub_permits: Arc::new(Semaphore::new(limits.sub_queries)),
            aggregate_permits: Arc::new(Semaphore::new(limits.aggregate_queries)),
            close_places: Arc::new(Semaphore::new(limits.max_closing_sockets)),
            limits,
            allowed_origins,
            local_origins,
            write_key_retention,
            next_id: AtomicU64::new(1),
            next_request: AtomicU64::new(1),
            database: OnceLock::new(),
            generation: RwLock::new(Generation { schema_version: None, web_build: String::new() }),
            generation_checks,
            build_check: RwLock::new(None),
            generation_closes: watch::Sender::new(0),
            channel_defs: watch::Sender::new(0),
            rule_changes: Arc::new(watch::Sender::new(0)),
            signal_ends: watch::Sender::new(0),
            counters: Arc::default(),
            slots: Arc::default(),
            authenticator: OnceLock::new(),
            timer: OnceLock::new(),
            share_verifier: OnceLock::new(),
            server_code,
            calls: RwLock::new(Arc::new(NoCalls)),
            channels: RwLock::new(Arc::new(NoChannels)),
            channel_table: Arc::default(),
            clock: RwLock::new(Arc::new(SystemClock)),
            #[cfg(feature = "test-support")]
            decided_calls: watch::Sender::new(0),
            stop: watch::Sender::new(None),
            tasks: Mutex::new(JoinSet::new()),
            rooms,
        })
    }

    /// The server code of this hub. With none, a write runs no JS. A write that started before the call keeps the
    /// server code that it had.
    pub fn attach_server_code(&self, code: Arc<dyn ServerCode>) {
        *self.server_code.write().unwrap_or_else(std::sync::PoisonError::into_inner) = code;
    }

    /// The call service of this hub. With none, no function exists and each `call` is `unknown_function`. A call that
    /// started before the change keeps the service that it had.
    pub fn attach_calls(&self, calls: Arc<dyn Calls>) {
        *self.calls.write().unwrap_or_else(std::sync::PoisonError::into_inner) = calls;
    }

    /// The call service now.
    fn calls(&self) -> Arc<dyn Calls> {
        self.calls.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The channel service of this hub. With none, no channel exists and each `chsub` is `unknown_channel`. A
    /// subscription that started before the change keeps the definition that it had until [`Hub::recheck_channel_defs`].
    pub fn attach_channels(&self, service: Arc<dyn ChannelService>) {
        *self.channels.write().unwrap_or_else(std::sync::PoisonError::into_inner) = service;
    }

    /// The channel service now.
    fn channels(&self) -> Arc<dyn ChannelService> {
        self.channels.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The clock of the channels of this hub: the `at` of each `chmsg`, and the time of the publish buckets. With none,
    /// the clock of the system.
    pub fn attach_clock(&self, clock: Arc<dyn Clock>) {
        self.rooms.attach_clock(clock.clone());
        *self.clock.write().unwrap_or_else(std::sync::PoisonError::into_inner) = clock;
    }

    /// The Yjs rooms of this hub. They read the hub's clock (`attach_clock`) for the park time, the transfer times and
    /// the binary bucket.
    #[must_use]
    pub fn rooms(&self) -> &Arc<Rooms> {
        &self.rooms
    }

    /// The closer of the connection `id` for the rooms (ruling 44): it drops the connection from the index, and its task
    /// closes with 1013 `fell_behind`, as for a commit feed that is full.
    pub(crate) fn closer(&self, id: u64) -> crate::rooms::Closer {
        let (connections, slots) = (self.connections.clone(), self.slots.clone());
        crate::rooms::Closer::new(move || {
            locked(&connections).remove(id);
            slots.changed();
        })
    }

    /// For `ferrobase_data::Options::on_yjs_append`: the appends that a row transaction committed (ruling 14). Each open
    /// room of their documents loads again from the store. It runs on the writer thread and never waits.
    #[must_use = "the callback does nothing until it is put in the database options"]
    pub fn on_yjs_append(&self) -> ferrobase_data::yjs::OnYjsAppend {
        let rooms = Arc::downgrade(&self.rooms);
        Box::new(move |appended| {
            if let Some(rooms) = rooms.upgrade() {
                rooms.store_notice(appended);
            }
        })
    }

    /// The time of the hub's clock, in milliseconds since the Unix epoch.
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.read().unwrap_or_else(std::sync::PoisonError::into_inner).now_ms()
    }

    /// The time of the hub's clock for a [`TokenBucket`] (which needs only a time that grows; a time before the epoch is
    /// 0).
    pub(crate) fn bucket_time(&self) -> std::time::Duration {
        std::time::Duration::from_millis(u64::try_from(self.now_ms()).unwrap_or(0))
    }

    /// Publishes `data` to each subscription of `channel` and `key`: a message of server code (`from` `None`), or of a
    /// client (`from` the user id, and `origin` the connection and `chsub` id of the subscription that published it, which
    /// does not get the message: spec 9.2 step 2). It returns when the message is in the queues of the connections, with
    /// the `at` of the hub's clock. The walk of the table removes the dead links (plan ruling 16).
    pub fn publish(&self, channel: &str, key: Option<&str>, data: serde_json::Value, from: Option<String>, origin: Option<(u64, String)>) {
        let message = Arc::new(Published { data: Arc::new(data), from, at: self.now_ms() });
        // The table's lock is held only for the walk: the pushes take the lock of each queue on their own.
        for link in self.channel_table.queues(channel, key) {
            let publisher = origin.as_ref().is_some_and(|(connection, sub)| *connection == link.connection && *sub == link.sub);
            if !publisher {
                link.queue.push(&link.sub, link.serial, message.clone());
            }
        }
    }

    /// The links of the channel subscriptions of `channel` and `key` in the hub's table, dead ones too. A test reading.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn channel_links(&self, channel: &str, key: Option<&str>) -> usize {
        self.channel_table.link_count(channel, key)
    }

    /// The server code now.
    fn server_code(&self) -> Arc<dyn ServerCode> {
        self.server_code.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Closes each socket with `code` and `reason`, takes no new upgrade (503) and no new `hello`, and returns
    /// when each connection task has ended. For a restart of the backend in the process: after it no task holds
    /// the database, and a client connects again (to a new hub) and resumes.
    pub async fn close_all(&self, code: u16, reason: &'static str) {
        let mut tasks = {
            let mut tasks = lock_tasks(&self.tasks);
            let mut index = locked(&self.connections);
            self.stop.send_replace(Some((code, reason)));
            let ids: Vec<u64> = index.feeds.keys().copied().collect();
            for id in ids {
                // A task that has ended dropped its receiver: nothing is left to close.
                if let Some(feed) = index.remove(id) {
                    let _ = feed.closer.send(HubClose { code, reason });
                }
            }
            std::mem::take(&mut *tasks)
        };
        // A task that panicked has ended too, which is all that the call waits for.
        while tasks.join_next().await.is_some() {}
    }

    /// The close code and reason of `close_all`, once it was called.
    fn stopped(&self) -> Option<(u16, &'static str)> {
        *self.stop.borrow()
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

    /// Takes a place of the limit of the share row of `key` (`share:<share row id>`), or `None` when its share
    /// connections are at `max_connections_per_user` (spec 2d section 14.5).
    fn admit_share(&self, key: &str) -> Option<ShareSlot> {
        let mut shares = self.slots.shares();
        let count = shares.get(key).copied().unwrap_or(0);
        if count >= self.limits.max_connections_per_user {
            return None;
        }
        shares.insert(key.to_string(), count + 1);
        Some(ShareSlot { slots: self.slots.clone(), key: key.to_string() })
    }

    /// The limits that `ready` tells a client.
    fn wire_limits(&self) -> WireLimits {
        WireLimits {
            max_frame_bytes: self.limits.max_frame_bytes,
            max_limit: ferrobase_data::MAX_LIMIT,
            max_snapshot_rows: self.limits.snapshot_rows,
            max_subscriptions: MAX_SUBSCRIPTIONS,
            write_key_retention_seconds: self.write_key_retention.as_secs(),
            rate_per_second: self.limits.rate_per_second,
            rate_burst: self.limits.rate_burst,
            key_values: self.limits.key_values,
            key_set_bytes: self.limits.key_set_bytes,
            connection_key_values: self.limits.connection_key_values,
            call_limit_ms: u64::try_from(self.limits.call_limit.as_millis()).unwrap_or(u64::MAX),
            max_calls_in_flight: self.limits.max_calls_in_flight,
            max_channels: self.limits.max_channels,
            max_channel_bytes: self.limits.channel_message_bytes,
            max_documents: self.limits.yjs.max_documents_per_connection,
            max_update_bytes: self.limits.yjs.max_update_bytes,
            chunk_bytes: self.limits.yjs.chunk_bytes,
            chunk_window: self.limits.yjs.chunk_window,
            max_transfer_bytes: self.limits.yjs.max_transfer_bytes,
            yjs_rate_per_second: self.limits.yjs.rate_per_second,
            yjs_rate_burst: self.limits.yjs.rate_burst,
        }
    }

    /// The sockets that count against the total limit now: from the upgrade, before `hello`, until the
    /// server ends the connection (before its close frame) or sees that the client ended it. A test and
    /// diagnostic reading.
    #[must_use]
    pub fn open_sockets(&self) -> usize {
        self.slots.sockets.load(Ordering::SeqCst)
    }

    /// The connections that `user` holds now: those with a successful `hello`, until they end, as in
    /// [`Hub::open_sockets`].
    #[must_use]
    pub fn user_connections(&self, user: &UserId) -> usize {
        self.slots.users().get(user).copied().unwrap_or(0)
    }

    /// Takes every permit of the queries of `sub` and holds them until the guard is dropped: it waits for the
    /// queries that run now to give theirs back. A test hook, to make the `sub` frames wait deterministically.
    #[cfg(feature = "test-support")]
    pub async fn hold_sub_permits(&self) -> tokio::sync::OwnedSemaphorePermit {
        hold_every_permit(&self.sub_permits, self.limits.sub_queries).await
    }

    /// Waits until `count` call answers are decided: each answer that `call_result` held or queued. A test hook.
    #[cfg(feature = "test-support")]
    pub async fn wait_calls_decided(&self, count: usize) {
        let mut decided = self.decided_calls.subscribe();
        // The sender lives in the hub, so the wait ends only with the count.
        let _ = decided.wait_for(|decided| *decided >= count).await;
    }

    /// The sockets that the server is closing now: each sends its close frame or drains a frame over the
    /// limit, and counts neither in [`Hub::open_sockets`] nor in a user's connections. At most
    /// `Limits::max_closing_sockets`. A test and diagnostic reading.
    #[must_use]
    pub fn closing_sockets(&self) -> usize {
        self.limits.max_closing_sockets.saturating_sub(self.close_places.available_permits())
    }

    /// Makes every connection task wait at its very end (after its last frame, before its socket is
    /// dropped) until the guard is dropped. A test hook: a place that a task gives back only at its end
    /// then never comes in time for a client that reconnects.
    #[cfg(feature = "test-support")]
    pub async fn hold_task_ends(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.gate.clone().write_owned().await
    }

    /// Makes every connection task that sent a close frame wait just after the send, until the guard is
    /// dropped. A test hook: what the task gives back after its close frame then never comes before the
    /// client reads the close frame.
    #[cfg(feature = "test-support")]
    pub async fn hold_closes(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.closes.clone().write_owned().await
    }

    /// Makes each `hello` wait between its read of the session and its join of the index, until the guard is dropped.
    /// A test hook: a revoke in that gap must still reach the connection (1c spec section 9.4).
    #[cfg(feature = "test-support")]
    pub async fn hold_hello_joins(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.joins.clone().write_owned().await
    }

    /// The `hello`s that wait at the gate of [`Hub::hold_hello_joins`] now. A test reading; [`Hub::until`] sees each
    /// change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn hellos_at_join(&self) -> usize {
        self.slots.probe.at_join.load(Ordering::SeqCst)
    }

    /// Makes each turn of each connection wait after it made its frames (with the channel messages it drained), before
    /// it sends them, until the guard is dropped. The gate stops every turn (the `hello` turn too), not only the turn
    /// that a test aims at. A test hook: a revoke in that gap must keep the data of the turn from the client (1c spec
    /// section 9.4).
    #[cfg(feature = "test-support")]
    pub async fn hold_turn_sends(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.sends.clone().write_owned().await
    }

    /// The turns that wait at the gate of [`Hub::hold_turn_sends`] now. A test reading; [`Hub::until`] sees each change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn turns_at_send(&self) -> usize {
        self.slots.probe.at_send.load(Ordering::SeqCst)
    }

    /// Makes each client text or binary frame wait between its read (from the socket or from the queue of frames) and
    /// its handling, until the guard is dropped. A test hook: a revoke in that gap must still refuse the frame.
    #[cfg(feature = "test-support")]
    pub async fn hold_frame_handles(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.frames.clone().write_owned().await
    }

    /// Makes the frames that the rooms send to each connection wait in its queue, until the guard is dropped. A test hook:
    /// the connection goes on with its other work (an open, its answer) meanwhile. Take it while no connection task
    /// waits for a room frame (for example while a frame waits at the gate of [`Hub::hold_frame_handles`]), as a task that
    /// waits holds a read guard.
    #[cfg(feature = "test-support")]
    pub async fn hold_room_frames(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.room_frames.clone().write_owned().await
    }

    /// Makes each send of binary frames wait, as a send to a client that does not read, until the guard is dropped (a
    /// test hook).
    #[cfg(feature = "test-support")]
    pub async fn hold_binary_sends(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.binary_sends.clone().write_owned().await
    }

    /// The sends that wait at the gate of [`Hub::hold_binary_sends`] now. A test reading; [`Hub::until`] sees each change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn binary_sends_held(&self) -> usize {
        self.slots.probe.at_binary_send.load(Ordering::SeqCst)
    }

    /// The client frames that wait at the gate of [`Hub::hold_frame_handles`] now. A test reading; [`Hub::until`] sees
    /// each change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn frames_at_handle(&self) -> usize {
        self.slots.probe.at_frame.load(Ordering::SeqCst)
    }

    /// Makes each decision of a channel function rule wait between its join and its handling (the publish of the `chpub`
    /// frames that waited for it, or the `chready` of a `chsub`), until the guard is dropped. A test hook: a revoke in that
    /// gap must still discard the waiting publishes.
    #[cfg(feature = "test-support")]
    pub async fn hold_rule_decisions(&self) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.slots.probe.decisions.clone().write_owned().await
    }

    /// The rule decisions that wait at the gate of [`Hub::hold_rule_decisions`] now. A test reading; [`Hub::until`] sees
    /// each change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn rule_decisions_at_handle(&self) -> usize {
        self.slots.probe.at_decision.load(Ordering::SeqCst)
    }

    /// The connection tasks that wait at the gate of [`Hub::hold_closes`] now: each has sent its close frame. A test
    /// reading; [`Hub::until`] sees each change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn held_closes(&self) -> usize {
        self.slots.probe.at_close.load(Ordering::SeqCst)
    }

    /// The frames that the connection tasks read after their close frame, while they waited for the client's close
    /// frame. A test reading; [`Hub::until`] sees each change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn frames_read_after_close(&self) -> usize {
        self.slots.probe.after_close_reads.load(Ordering::SeqCst)
    }

    /// The connection tasks that run now. A test reading.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn live_tasks(&self) -> usize {
        self.slots.probe.tasks.load(Ordering::SeqCst)
    }

    /// Waits until `done` is true. It is checked again at each change of the open sockets, of a user's
    /// connections, of the closing sockets and of the live tasks: an event, not a time.
    ///
    /// # Panics
    ///
    /// When `done` is not true within `HANG_GUARD`, with `what` in the message: a guard against a hang,
    /// not a check of time.
    #[cfg(feature = "test-support")]
    pub async fn until(&self, what: &str, done: impl Fn(&Hub) -> bool) {
        let wait = async {
            loop {
                let changed = self.slots.probe.changed.notified();
                tokio::pin!(changed);
                // Registered before the check: a change between the check and the wait is not lost.
                changed.as_mut().enable();
                if done(self) {
                    return;
                }
                changed.await;
            }
        };
        if tokio::time::timeout(crate::test_support::HANG_GUARD, wait).await.is_err() {
            panic!("`{what}` did not happen within the hang guard");
        }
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

    /// Takes every permit of the change-feed queries and holds them until the guard is dropped: it waits for
    /// the feed queries that run now (of a connection that was just cut, for example) to give theirs back, and
    /// no feed query starts meanwhile. A test hook, to saturate the feed deterministically.
    #[cfg(feature = "test-support")]
    pub async fn hold_feed_permits(&self) -> tokio::sync::OwnedSemaphorePermit {
        hold_every_permit(&self.feed_permits, self.limits.feed_queries).await
    }

    /// Takes every permit of the re-runs of live aggregates and holds them until the guard is dropped: it waits
    /// for the re-runs that run now, and no re-run starts its query meanwhile. A test hook, to make the re-runs
    /// wait deterministically.
    #[cfg(feature = "test-support")]
    pub async fn hold_aggregate_permits(&self) -> tokio::sync::OwnedSemaphorePermit {
        hold_every_permit(&self.aggregate_permits, self.limits.aggregate_queries).await
    }

    /// For `ferrobase_data::Options`. It runs on the writer thread and never waits: a connection
    /// whose channel is full is removed and its socket closed, so the client reconnects and takes new
    /// snapshots. A connection that has gone is removed too.
    #[must_use = "the callback does nothing until it is put in the database options"]
    pub fn on_commit(&self) -> Box<dyn Fn(Arc<Commit>) + Send> {
        let connections = self.connections.clone();
        let counters = self.counters.clone();
        let rooms = Arc::downgrade(&self.rooms);
        Box::new(move |commit| {
            counters.latest_commit.fetch_max(commit.seq, Ordering::Relaxed);
            // The rooms first (ruling 50): they mark the rooms that the commit affects, so that no frame of a room (an
            // awareness relay too) goes out between the publish of the commit and its mark. Before the lock of the
            // index: no code calls into the rooms while it holds `connections` (the lock order of `rooms::room`). The
            // rooms only mark and queue; the checks run on their recheck task.
            if let Some(rooms) = rooms.upgrade() {
                rooms.on_commit(&commit);
            }
            let mut index = locked(&connections);
            let dropped: Vec<u64> = index
                .feeds
                .iter()
                .filter(|(_, feed)| matches!(feed.commits.try_send(commit.clone()), Err(TrySendError::Full(_) | TrySendError::Closed(_))))
                .map(|(id, _)| *id)
                .collect();
            for id in dropped {
                // The feed and its closer go with no value: the task closes with 1013 (`fell_behind`).
                index.remove(id);
            }
        })
    }

    /// For `ferrobase_data::Options::on_raise`: rows changed with no `_seq` (a `with_writer` closure, an operation, a down
    /// step, an uninstall), and the number and the horizon moved. Each connection in the index closes with 1012
    /// `data_changed`. It runs on the writer thread before the next command, and each connection leaves the index under
    /// its lock, so no later commit reaches a connection that holds rows from before the raise: a later commit frame would
    /// move the client's number past the horizon, and the changed rows would never come. The client connects again with
    /// its number, which is below the horizon, and takes snapshots. It never waits.
    #[must_use = "the callback does nothing until it is put in the database options"]
    pub fn on_raise(&self) -> Box<dyn Fn(u64) + Send> {
        let connections = self.connections.clone();
        let rooms = Arc::downgrade(&self.rooms);
        Box::new(move |seq| {
            // Rows of open documents can have changed with no Yjs write (a data step of a migration): each open room loads
            // again from the store (ruling 43).
            if let Some(rooms) = rooms.upgrade() {
                rooms.reload_all();
            }
            let mut index = locked(&connections);
            let all: Vec<u64> = index.feeds.keys().copied().collect();
            if !all.is_empty() {
                tracing::info!(
                    seq,
                    connections = all.len(),
                    "rows changed with no sequence number; each sync connection closes and takes snapshots"
                );
            }
            index.close(all, RAISED);
        })
    }

    /// For `ferrobase_data::Options::on_rules`: a read rule changed with no operation (an install of a new audit set
    /// changes the `_auditTarget` rule of `audit`). Each connection that holds a subscription, an aggregate or a pending
    /// query on a collection whose read rule follows the audit set closes with 1012 `rules_changed`: its client connects
    /// again and takes snapshots under the new rule (a dependent collection never takes a delta). A schema rule change of an
    /// operation closes the sockets in the same way (`Hub::close_generation`). It runs on the writer thread and never waits.
    #[must_use = "the callback does nothing until it is put in the database options"]
    pub fn on_rules(&self) -> Box<dyn Fn() + Send> {
        let changes = self.rule_changes.clone();
        // `send_modify` takes the value's own lock for the increment only, and works with no receiver.
        Box::new(move || changes.send_modify(|count| *count += 1))
    }

    /// Ends now each open window of change signals: a test with a long `Limits::signal_window` decides the end.
    #[cfg(feature = "test-support")]
    pub fn end_signal_windows(&self) {
        self.signal_ends.send_modify(|count| *count += 1);
    }

    /// Gives the hub the database it reads and writes, and the schema version that `ready` reports. The
    /// schema is read from the database. The caller computes `schema_version` after the migrations ran.
    ///
    /// # Panics
    ///
    /// When the hub has a database already.
    pub fn attach(self: &Arc<Self>, database: Arc<Database>, schema_version: String) {
        assert!(self.database.set(database.clone()).is_ok(), "a hub takes one database");
        self.rooms.attach_database(database);
        self.set_generation(schema_version, String::new());
    }

    /// Runs the start-up text pass (ruling 63): each document whose derived text is behind its appends is written. The
    /// pass writes rows, so call it after `attach`, and after the server code of the database can run those writes.
    pub fn write_stale_texts(&self) {
        self.rooms.write_stale_texts();
    }

    /// Enqueues the after-append job of each document whose appends are not notified (spec 15.3). Call it at a start,
    /// after `attach`, `attach_server_code` and the recovery of the job runner.
    pub fn enqueue_pending_triggers(&self) {
        self.rooms.queue_pending_triggers_at_start();
    }

    /// The server code changed (a reload, or a live swap): a document whose trigger failed can run again. Call it before
    /// [`Hub::enqueue_pending_triggers`].
    pub fn forget_trigger_runs(&self) {
        self.rooms.forget_trigger_tried();
    }

    /// The schema version that `ready` reports now, or `None` before `attach`.
    #[must_use]
    pub fn schema_version(&self) -> Option<String> {
        self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).schema_version.clone()
    }

    /// Sets the current generation: the schema version, and the client build id of the web files (ruling 21; empty for
    /// none). A `hello` after it is checked against it, and answered with the new schema version. It closes nothing:
    /// [`Hub::close_generation`] and [`Hub::close_stale`] do. It takes no lock but its own, so the swap of an operation
    /// can call it on the writer thread.
    pub fn set_generation(&self, schema_version: String, web_client_build: String) {
        let generation = Generation { schema_version: Some(schema_version), web_build: web_client_build };
        *self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner) = generation;
    }

    /// Gives the hub the check of native builds (ruling 18). A `hello` that began before the call keeps the check that it
    /// had.
    pub fn attach_build_check(&self, check: Arc<dyn BuildCheck>) {
        *self.build_check.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(check);
    }

    /// An operation: closes each socket, with and with no `hello`, with 4005 and `generation_changed`. The hub goes on
    /// serving: the next `hello` is answered in the generation of `set_generation`. It sends on channels and takes the
    /// lock of the index as [`Hub::close_stale`] does, so the swap of an operation can call it on the writer thread
    /// (ruling 17). It takes each socket with a `hello` out of the index now: the raise of the same operation, after
    /// the swap (`Hub::on_raise`), then finds no socket to close with 1012, and the client gets 4005.
    pub fn close_generation(&self) {
        let mut index = locked(&self.connections);
        let all: Vec<u64> = index.feeds.keys().copied().collect();
        index.close(all, GENERATION_CHANGED);
        drop(index);
        // `send_modify` takes the value's own lock for the increment only, and works with no receiver.
        self.generation_closes.send_modify(|closes| *closes += 1);
    }

    /// A `SIGHUP` reload (ruling 19): closes with 4005 only each socket whose `hello` has a field that differs from the
    /// current generation. A socket with no field that differs, and one with no `hello`, stays. With
    /// `HubConfig::generation_checks` off it closes nothing. A swap of the server code calls it, so it also checks the
    /// channel subscriptions of the sockets that stay ([`Hub::recheck_channel_defs`]).
    pub fn close_stale(&self) {
        self.close_stale_sparing(&[]);
    }

    /// The definitions of the channels can have changed: a swap of the server code, or the stop of a Rust package (plan
    /// 2d-2, ruling AF). Each connection compares each of its channel subscriptions with the definition of the channel
    /// service now. A channel that is gone or different ends the subscription with `chclosed` and `channel_changed` (a
    /// `chsub` that waits for its function rule gets an `error` with that code); the client can send `chsub` again, under
    /// the new rule. A subscription whose channel is the same stays. A deployer's rule fix applies to the open
    /// subscriptions, as a schema rule change closes the sockets. It sends on a channel and takes no lock, so the swap of
    /// an operation can call it on the writer thread.
    pub fn recheck_channel_defs(&self) {
        // `send_modify` takes the value's own lock for the increment only, and works with no receiver.
        self.channel_defs.send_modify(|changes| *changes += 1);
    }

    /// An operation whose release of the native bundles of `spared` did not happen (plan 4c, Task 14): as
    /// [`Hub::close_generation`] for each socket that joined with a `hello`, but a socket whose `hello` names a platform
    /// of `spared` stays open (its client would find no update after a 4005). A socket with no `hello` yet stays: its
    /// `hello` is checked against the generation of `set_generation`. With `spared` empty it is `close_generation`. It
    /// takes the lock of the index as [`Hub::close_stale`] does, so the swap of an operation can call it on the writer
    /// thread. A socket that stays checks its channel subscriptions ([`Hub::recheck_channel_defs`]).
    pub fn close_generation_sparing(&self, spared: &[ClientPlatform]) {
        self.recheck_channel_defs();
        if spared.is_empty() {
            self.close_generation();
            return;
        }
        let mut index = locked(&self.connections);
        let closed: Vec<u64> = index
            .feeds
            .iter()
            .filter(|(_, feed)| !feed.hello.platform.is_some_and(|platform| spared.contains(&platform)))
            .map(|(id, _)| *id)
            .collect();
        index.close(closed, GENERATION_CHANGED);
    }

    /// [`Hub::close_stale`], but a socket whose `hello` names a platform of `spared` stays open.
    pub fn close_stale_sparing(&self, spared: &[ClientPlatform]) {
        self.recheck_channel_defs();
        // The check of the store runs outside the lock of the index, which `on_commit` takes on the writer thread.
        let hellos: Vec<(u64, HelloFields, Generation)> = locked(&self.connections)
            .feeds
            .iter()
            .filter(|(_, feed)| !feed.hello.platform.is_some_and(|platform| spared.contains(&platform)))
            .map(|(id, feed)| (*id, feed.hello.clone(), feed.joined.clone()))
            .collect();
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let stale: Vec<u64> = hellos
            .into_iter()
            .filter(|(_, hello, joined)| {
                let unproven = self.generation_checks && hello.schema_version.is_none() && hello.build.is_none() && *joined != current;
                unproven || self.is_stale(hello)
            })
            .map(|(id, _, _)| id)
            .collect();
        if !stale.is_empty() {
            tracing::debug!(connections = stale.len(), code = CLOSE_GENERATION_CHANGED, "closing the connections of a stale build");
        }
        // A connection that left the index meanwhile is gone already: `Index::close` skips it.
        locked(&self.connections).close(stale, GENERATION_CHANGED);
    }

    /// True when `hello` names a schema version or a build that is not the current generation. A field that the hello
    /// does not have is not checked, and with `HubConfig::generation_checks` off nothing is stale.
    fn is_stale(&self, hello: &HelloFields) -> bool {
        if !self.generation_checks {
            return false;
        }
        let (schema_version, web_build) = {
            let generation = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            (generation.schema_version.clone(), generation.web_build.clone())
        };
        if let (Some(sent), Some(current)) = (&hello.schema_version, &schema_version)
            && sent != current
        {
            return true;
        }
        match (hello.platform, hello.build.as_deref()) {
            // A server that knows no web build (`web_build` empty) cannot say that a web client is stale.
            (Some(ClientPlatform::Web), Some(build)) => !web_build.is_empty() && build != web_build,
            (Some(platform @ (ClientPlatform::Ios | ClientPlatform::Android)), Some(build)) => {
                let check = self.build_check.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                check.is_some_and(|check| check.stale(platform, build))
            }
            _ => false,
        }
    }

    /// Gives the hub the authenticator of `hello` tokens and `token` frames (1c spec section 9). The server calls it
    /// after `Auth::open` and before its listener opens; the auth crate needs the database, which needs the hub's
    /// `on_commit` first.
    ///
    /// # Panics
    ///
    /// On a second call: a hub takes one authenticator.
    ///
    /// `timer` is the clock of the authenticator: a connection whose identity has an `expires_at` closes at that time
    /// on it (an impersonation session; plan Task 15).
    pub fn attach_authenticator(&self, authenticator: Arc<dyn Authenticator>, timer: Arc<dyn Timer>) {
        assert!(self.authenticator.set(authenticator).is_ok(), "a hub takes one authenticator");
        // `set` of the authenticator succeeded, so this is the first call: the cell is empty.
        let _ = self.timer.set(timer);
    }

    /// The verifier of `hello` `share` tokens (spec 2d section 14.5; ruling 17). The expiry of a share connection runs on
    /// the clock of the rooms (`attach_clock`).
    ///
    /// # Panics
    ///
    /// On a second call: a hub takes one share verifier.
    pub fn attach_share_verifier(&self, verifier: Arc<dyn crate::rooms::share::ShareVerifier>) {
        assert!(self.share_verifier.set(verifier).is_ok(), "a hub takes one share verifier");
    }

    /// What the change feed of dependent subscriptions did so far.
    #[must_use]
    pub fn feed_counts(&self) -> FeedCounts {
        FeedCounts {
            skipped_commits: self.counters.skipped_commits.load(Ordering::Relaxed),
            ahead_reads: self.counters.ahead_reads.load(Ordering::Relaxed),
            partly_ahead_reads: self.counters.partly_ahead_reads.load(Ordering::Relaxed),
            prefetch_queries: self.counters.prefetch_queries.load(Ordering::Relaxed),
            full_queries: self.counters.full_queries.load(Ordering::Relaxed),
            id_queries: self.counters.id_queries.load(Ordering::Relaxed),
            waiting: self.counters.feed_waiting.load(Ordering::Relaxed),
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
        locked(&self.connections).feeds.len()
    }

    /// The connections that the hub holds for the session `id` now (1c spec section 9.4). A test and diagnostic
    /// reading.
    #[must_use]
    pub fn session_connections(&self, id: &str) -> usize {
        locked(&self.connections).by_session.get(id).map_or(0, HashSet::len)
    }

    /// The commits in the channels of the connections that their tasks have not taken yet (to handle or to
    /// queue). A test reading; [`Hub::until`] sees each change.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn unread_commits(&self) -> usize {
        locked(&self.connections).feeds.values().map(|feed| feed.commits.max_capacity() - feed.commits.capacity()).sum()
    }

    /// The count of revokes so far (`Index::revokes`).
    fn revokes(&self) -> u64 {
        locked(&self.connections).revokes
    }

    fn next_connection_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// A new request id for the log: a ULID of the time now and 80 random bits. When the system gives no random bytes, a
    /// count of this hub takes their place: the id is for the log, not a secret.
    fn request_id(&self) -> String {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX));
        let mut random = [0u8; 10];
        if getrandom::fill(&mut random).is_err() {
            random = fallback_random(&self.next_request);
        }
        new_ulid(now_ms, random)
    }

    /// Puts the connection into the index, and returns the count of revokes at that moment; or gives the close code and
    /// reason of `close_all` when it was called: the check and the insert are under the lock that `close_all` takes to
    /// close the connections.
    fn register(
        self: &Arc<Self>,
        id: u64,
        holder: Option<(&UserId, &Binding)>,
        hello: &HelloFields,
    ) -> Result<(Registration, FeedReceiver, u64), (u16, &'static str)> {
        let (commits, commits_receiver) = mpsc::channel(self.limits.commit_buffer);
        let (closer, closed) = oneshot::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let mut index = locked(&self.connections);
        if let Some(stopped) = self.stopped() {
            return Err(stopped);
        }
        let joined = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let holder = holder.map(|(user, binding)| (user.clone(), binding.clone()));
        let feed = Feed { commits, closer, dropped: dropped.clone(), holder, hello: hello.clone(), joined };
        index.insert(id, feed);
        let revokes = index.revokes;
        drop(index);
        Ok((
            Registration { connections: self.connections.clone(), id },
            FeedReceiver { commits: commits_receiver, closed, dropped },
            revokes,
        ))
    }

    /// Closes each connection that `ids` finds in the index, under its lock, with `close`.
    fn close_where(&self, close: HubClose, ids: impl FnOnce(&Index) -> Vec<u64>) {
        let mut index = locked(&self.connections);
        let found = ids(&index);
        if !found.is_empty() {
            tracing::debug!(connections = found.len(), code = close.code, reason = close.reason, "closing the connections of a revoke");
        }
        index.close(found, close);
    }

    /// The `Sockets` of this hub for the auth service: a weak hold (see `impl Sockets for Weak<Hub>`).
    #[must_use]
    pub fn sockets(self: &Arc<Self>) -> Arc<dyn Sockets> {
        Arc::new(Arc::downgrade(self))
    }
}

/// How a revoke reaches the sockets (1c spec section 9.4): each function closes the matching connections at once. A
/// connection leaves the index before its close frame, so no later commit reaches it.
impl Sockets for Hub {
    fn end_sessions(&self, sessions: &[String]) {
        self.close_where(END, |index| sessions.iter().flat_map(|id| ids_of(&index.by_session, id.as_str())).collect());
    }

    fn end_user(&self, user: &UserId) {
        self.close_where(END, |index| ids_of(&index.by_user, user));
    }

    fn end_api_token(&self, id: &str) {
        self.close_where(END, |index| ids_of(&index.by_token, id));
    }

    fn end_user_api_tokens(&self, user: &UserId) {
        self.close_where(END, |index| {
            ids_of(&index.by_user, user)
                .into_iter()
                .filter(|id| index.feeds.get(id).is_some_and(|feed| matches!(feed.holder, Some((_, Binding::ApiToken(_))))))
                .collect()
        });
    }

    fn refresh_user(&self, user: &UserId) {
        self.close_where(REFRESH, |index| ids_of(&index.by_user, user));
    }

    fn refresh_sessions(&self, sessions: &[String]) {
        self.close_where(REFRESH, |index| sessions.iter().flat_map(|id| ids_of(&index.by_session, id.as_str())).collect());
    }

    fn refuse_generations(&self, dead: &[(String, i64, i64)]) {
        self.close_where(INVALID, |index| {
            let of_range = |(session, low, high): &(String, i64, i64)| {
                let mut ids = ids_of(&index.by_session, session.as_str());
                ids.retain(|id| {
                    matches!(
                        index.feeds.get(id).and_then(|feed| feed.holder.as_ref()),
                        Some((_, Binding::Session { generation, .. })) if (*low..=*high).contains(generation)
                    )
                });
                ids
            };
            dead.iter().flat_map(of_range).collect()
        });
    }
}

/// The hub held weakly. The auth service holds its `Sockets` so: the hub holds the authenticator, which holds the auth
/// service, and a strong hold both ways would keep both alive for ever. When the hub has gone, no socket is open.
impl Sockets for std::sync::Weak<Hub> {
    fn end_sessions(&self, sessions: &[String]) {
        if let Some(hub) = self.upgrade() {
            hub.end_sessions(sessions);
        }
    }

    fn end_user(&self, user: &UserId) {
        if let Some(hub) = self.upgrade() {
            hub.end_user(user);
        }
    }

    fn end_api_token(&self, id: &str) {
        if let Some(hub) = self.upgrade() {
            hub.end_api_token(id);
        }
    }

    fn end_user_api_tokens(&self, user: &UserId) {
        if let Some(hub) = self.upgrade() {
            hub.end_user_api_tokens(user);
        }
    }

    fn refresh_user(&self, user: &UserId) {
        if let Some(hub) = self.upgrade() {
            hub.refresh_user(user);
        }
    }

    fn refresh_sessions(&self, sessions: &[String]) {
        if let Some(hub) = self.upgrade() {
            hub.refresh_sessions(sessions);
        }
    }

    fn refuse_generations(&self, dead: &[(String, i64, i64)]) {
        if let Some(hub) = self.upgrade() {
            hub.refuse_generations(dead);
        }
    }
}

fn lock_tasks(tasks: &Mutex<JoinSet<()>>) -> MutexGuard<'_, JoinSet<()>> {
    // The set has no invariant that a panic can break half way.
    tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Removes the connection from the hub on every way out of its task.
#[must_use = "dropping the registration removes the connection from the hub"]
struct Registration {
    connections: Connections,
    id: u64,
}

/// The state of a share connection after its `hello` (spec 2d section 14.5): the claims of its credential and its place
/// in the index. Its expiry is the expiry wait of the connection (`Connection::expiry`), which closes the socket with
/// 4002 for a share connection.
pub(crate) struct ShareSession {
    /// The claims of the credential of the `hello`.
    pub(crate) claims: Arc<crate::rooms::share::ShareClaims>,
    _registration: Registration,
    /// The share collection of the claims in the rooms' set of share collections (review M8).
    _collection: crate::rooms::share::ShareCollectionHold,
}

impl Drop for Registration {
    fn drop(&mut self) {
        locked(&self.connections).remove(self.id);
    }
}

/// The WebSocket endpoint at `/ws`. Attach the database to the hub before a client connects.
pub fn router(hub: Arc<Hub>) -> Router {
    Router::new().route("/ws", get(upgrade)).with_state(hub)
}

/// The listener to serve the router on: each accepted socket gets `TCP_NODELAY`. The server writes each frame as
/// its own small write, often several in a row (an answer, then a commit). With Nagle's algorithm a small write waits
/// until the peer acknowledges the one before it, and a peer that delays its acknowledgement (Linux: up to 40 ms)
/// holds that frame for the whole delay: a client waits about 40 ms for a frame that was ready at once.
///
/// The first head of each connection must be complete in [`crate::head_timeout::HEAD_TIMEOUT`] (a client that sends a
/// head a byte at a time cannot hold a connection for ever).
///
/// The type is named (not `impl Listener`) and is a `TapIo`, so that axum's `ConnectInfo<SocketAddr>` works with it: the
/// auth guard and the throttle of routes read the peer address.
pub fn listener(tcp: tokio::net::TcpListener) -> Served {
    axum::serve::ListenerExt::tap_io(
        crate::head_timeout::HeadTimeoutListener::new(crate::head_timeout::nodelay(tcp), crate::head_timeout::HEAD_TIMEOUT),
        keep_socket as fn(&mut crate::head_timeout::HeadTimeoutIo<tokio::net::TcpStream>),
    )
}

/// The type of [`listener`].
pub type Served =
    axum::serve::TapIo<crate::head_timeout::HeadTimeoutListener, fn(&mut crate::head_timeout::HeadTimeoutIo<tokio::net::TcpStream>)>;

/// `TapIo` is there for the `ConnectInfo` of axum; the socket needs no change here.
fn keep_socket(_socket: &mut crate::head_timeout::HeadTimeoutIo<tokio::net::TcpStream>) {}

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
///
/// This endpoint has no address of the client: its calls get `None` (`ctx.client` is `null`).
async fn upgrade(State(hub): State<Arc<Hub>>, request: Request) -> Response {
    upgrade_on(hub, None, request).await
}

/// The upgrade of the sync socket for `hub`, for a router that chooses the hub for each request (a server that
/// starts its backend again in the process serves a new hub on the same listener). The checks are those of the
/// endpoint of [`router`]; a hub after [`Hub::close_all`] answers 503.
///
/// `client` is the address of the client, which the caller computes one time from the peer and its trusted proxies. The
/// hub keeps it for the life of the socket and gives it to each call; no later frame changes it.
pub async fn upgrade_on(hub: Arc<Hub>, client: Option<IpAddr>, mut request: Request) -> Response {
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
        && !origin.to_str().is_ok_and(|origin| origin_is_allowed(&hub, origin))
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
    let span =
        tracing::debug_span!("connection", id, user.id = Empty, protocol = Empty, client.build = Empty, client.schema_version = Empty);
    let max = hub.limits.max_frame_bytes;
    let config = WebSocketConfig::default().max_message_size(Some(max)).max_frame_size(Some(max));
    // Before the answer goes out: a `close_generation` after the client has its answer must reach this socket, also when
    // the task has not started yet.
    let generation_closes = hub.generation_closes.subscribe();
    let task = {
        let hub = hub.clone();
        async move {
            match on_upgrade.await {
                Ok(upgraded) => {
                    let socket = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config)).await;
                    serve(socket, hub, id, slot, client, generation_closes).await;
                }
                Err(failure) => tracing::debug!(error = %failure, "the upgrade failed"),
            }
        }
        .instrument(span)
    };
    {
        // The check and the spawn are under the lock that `close_all` takes: a task starts before it, and is
        // waited for, or not at all.
        let mut tasks = lock_tasks(&hub.tasks);
        if hub.stopped().is_some() {
            tracing::debug!(code = "closing", "an upgrade is refused: the hub closes all its sockets");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        // The results of the tasks that ended are taken out, so the set holds about the live tasks only.
        while tasks.try_join_next().is_some() {}
        // The session runs in the current span, the `org` span of the request of a supervised instance (plan 9-1,
        // ruling 16); its `connection` span is a child of it.
        ferrobase_spawn::spawn_in(&mut tasks, task);
    }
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

/// True for an origin that may open a socket, and that may send a request with a method other than GET to
/// `/api/auth` (auth spec 11.1): a local origin, the public URL's origin, or an `--allow-origin` value (the hub's
/// allowed origins). One list for both, so the two checks cannot drift apart.
#[must_use]
pub fn origin_is_allowed(hub: &Hub, origin: &str) -> bool {
    (hub.local_origins && origin_allowed(origin)) || hub.allowed_origins.iter().any(|allowed| allowed.matches(origin))
}

/// True for an `http(s)` origin whose host is exactly `localhost`, `127.0.0.1` or `[::1]`, with an optional port.
#[must_use]
pub fn origin_allowed(origin: &str) -> bool {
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
    /// sent; `Limits::snapshot_rows` bounds it. For a key subscription, `held` gives the key value of each row
    /// of `sent`, so that a `remove` drops the rows of its values from `sent` at once (the client drops
    /// them itself); it is empty for any other subscription.
    Queried { sent: BTreeMap<RowId, u64>, held: BTreeMap<RowId, String> },
}

/// One watch of change signals.
#[derive(Default)]
struct Watch {
    /// The watched collections: at most `MAX_WATCH_NAMES`.
    names: BTreeSet<CollectionName>,
    /// Those of `names` with a commit in the open window.
    pending: BTreeSet<CollectionName>,
}

/// Why `user` cannot watch `collection` under `schema` (the code and the message of `watching.refused`), or `None`.
/// `watch` and each commit ask here: a socket that an operation spares keeps its watches, and the rules can change.
fn watch_refusal(schema: &ferrobase_data::Schema, collection: &CollectionName, user: &User) -> Option<(&'static str, &'static str)> {
    let Some(definition) = schema.collections.get(collection) else {
        return Some(("unknown_collection", "the schema has no such collection"));
    };
    match &definition.rules.read {
        None => Some(("not_allowed", "the collection has no read rule")),
        Some(rule) if !rule.can_pass(user) => Some(("forbidden", "the read rule of the collection refuses this user")),
        Some(_) => None,
    }
}

/// Marks in each watch the collections that `commit` changed and that `user` can still watch. True when a watch has one.
fn mark_watches(watches: &mut BTreeMap<String, Watch>, commit: &Commit, schema: &ferrobase_data::Schema, user: &User) -> bool {
    if watches.is_empty() {
        return false;
    }
    // A bulk commit has many rows of one collection: each watched collection is checked one time.
    let touched: BTreeSet<&CollectionName> = commit
        .changes
        .iter()
        .map(|change| &change.collection)
        .filter(|collection| watches.values().any(|watch| watch.names.contains(*collection)))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|collection| watch_refusal(schema, collection, user).is_none())
        .collect();
    let mut marked = false;
    for watch in watches.values_mut() {
        for collection in watch.names.iter().filter(|name| touched.contains(name)) {
            marked = true;
            watch.pending.insert(collection.clone());
        }
    }
    marked
}

struct Subscription {
    collection: CollectionName,
    /// The client's filter as it came. `Database::query` and `query_ids` mask it themselves.
    filter: Option<Expr>,
    /// The window of an ordered subscription: its order and the end that its snapshot fixed. The queried
    /// path passes it to `Database::query_window` and `query_window_ids`, apart from the client's filter.
    window: Option<Window>,
    /// The rows of the snapshot (or of the delta), counted against `MAX_CONNECTION_ROWS` while the subscription
    /// lives. The rows of an `expanded` do not count: the server keeps nothing of them.
    rows: usize,
    tracking: Tracking,
    /// The client's rows for this subscription include every commit up to this sequence number, so a
    /// commit at or below it is skipped. It starts at the number of the snapshot or the delta. For a queried subscription
    /// it moves to the number of the state that a full query read (which can be past the commit being
    /// handled); after an id query it moves to the commit being handled only, because that query read
    /// the later state for the changed ids alone (see `follow`).
    synced_seq: u64,
    /// The plan of a `sub` with `expand`, when `Limits::prefetch` is on: the `change` frames of a commit
    /// get their `expanded` from it (`prefetch`), and so does each `keyed`.
    plan: Option<ExpandPlan>,
    /// The set of a key subscription (whose `filter` and `window` are none).
    keys: Option<KeySet>,
    /// The search of a `sub` with `search`. With it, `tracking` is always `Queried` and `window` is always `Some`: the
    /// feed asks `Database::search_window` and `search_window_ids`, as no in-memory path can see a match (1d spec 10.1).
    search: Option<CheckedSearch>,
}

/// The message of `invalid_search` for a `sub` with `search` that lacks `orderBy` or `limit` (1d spec 8.5).
const NEEDS_ORDER_AND_LIMIT: &str = "a sub with search needs orderBy and limit";

/// A `sub` as it came, apart from its order.
struct SubRequest {
    id: String,
    address: String,
    /// The `where`: `None` when the key is missing, `Some(None)` for null.
    filter: Option<Option<Json>>,
    keys: Option<KeySpec>,
    since: Option<u64>,
    expand: Option<Vec<String>>,
    search: Option<SearchSpec>,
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
    /// The rows at `seq`; the window that the snapshot fixed, for an ordered `sub`; the rows of each node of
    /// the plan that is not left out, for a `sub` with a plan (else empty).
    Snapshot { rows: Vec<Row>, seq: u64, window: Option<Window>, nodes: Vec<NodeRows> },
    /// What changed after `since` (with the nodes of its rows, for a `sub` with a plan); the window that the
    /// `sub` gave, for an ordered `sub`.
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
    /// The number to give a delta from: the client's, on a resumed connection, for a collection that is not
    /// dependent.
    resume_from: Option<u64>,
    dependent: bool,
    /// The plan of a `sub` with `expand` (when `Limits::prefetch` is on), and the bounds of its read: the
    /// query reads the rows and every node in one read transaction.
    plan: Option<(ExpandPlan, ExpandLimits)>,
    /// The key field and the values of a `sub` with `keys`: the query reads the rows of the values.
    keys: Option<(KeyField, Vec<RowId>)>,
    /// The search of a `sub` with `search`, whose `ordered` is always a `limit`: the query is `Database::search`.
    search: Option<CheckedSearch>,
    /// The budget of a search, in progress-handler operations (`Limits::search_ops`).
    search_ops: u64,
}

/// The query of a `sub`, on a blocking thread: a delta from `resume_from` when the server can give one,
/// else a snapshot (an ordered window for an ordered `sub`). With a plan, either one reads the nodes of its
/// rows in the same read transaction. A `sub` with a search always gets the snapshot of `Database::search`.
fn answer_sub(database: &Database, user: &User, query: SubQuery) -> Result<Answer, QueryError> {
    let SubQuery { collection, filter, ordered, since, resume_from, dependent, plan, keys, search, search_ops } = query;
    let (collection, filter) = (&collection, filter.as_ref());
    if let Some(search) = search {
        let Some((terms, Extent::Limit(limit))) = ordered else {
            return Err(QueryError::InvalidSearch(SearchError::Shape(NEEDS_ORDER_AND_LIMIT)));
        };
        let snapshot = database.search(user, collection, filter, &search, &terms, limit, search_ops)?;
        let window = Some(Window { order: terms, end: snapshot.end });
        return Ok(Answer::Snapshot { rows: snapshot.rows, seq: snapshot.seq, window, nodes: Vec::new() });
    }
    if let Some((key, values)) = keys {
        let no_delta = if dependent { "dependent" } else { "not_resumed" };
        return Ok(match answer_keys(database, user, KeysQuery { key, values, since, resume_from, no_delta, plan })? {
            KeysAnswer::Full { rows, seq, nodes } => Answer::Snapshot { rows, seq, window: None, nodes },
            KeysAnswer::Delta { since, delta } => Answer::Delta { since, delta, window: None },
        });
    }
    if let Some(since) = resume_from {
        match known_window(ordered.as_ref()) {
            Some(window) => {
                let resume = match &plan {
                    Some((plan, limits)) => {
                        database.query_delta_expanded(user, collection, filter, window.as_ref(), since, (plan, *limits))?
                    }
                    None => match &window {
                        None => database.query_delta(user, collection, filter, since)?,
                        Some(window) => database.query_window_delta(user, collection, filter, window, since)?,
                    },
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
    if let Some((plan, limits)) = &plan {
        let order = ordered.as_ref().map(|(terms, extent)| (terms.as_slice(), extent));
        let snapshot = database.query_expanded(user, collection, filter, order, plan, *limits)?;
        let window = match (ordered, snapshot.end) {
            (Some((terms, _)), Some(end)) => Some(Window { order: terms, end }),
            _ => None,
        };
        return Ok(Answer::Snapshot { rows: snapshot.rows, seq: snapshot.seq, window, nodes: snapshot.nodes });
    }
    // An ordered sub reads its window (the end value, then the rows, in one read transaction); the
    // end value is checked there against the first term's field.
    match ordered {
        None => database.query(user, collection, filter).map(|snapshot| Answer::Snapshot {
            rows: snapshot.rows,
            seq: snapshot.seq,
            window: None,
            nodes: Vec::new(),
        }),
        Some((terms, extent)) => database.query_ordered(user, collection, filter, &terms, &extent).map(|snapshot| Answer::Snapshot {
            rows: snapshot.rows,
            seq: snapshot.seq,
            window: Some(Window { order: terms, end: snapshot.end }),
            nodes: Vec::new(),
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
pub(crate) struct Ended {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    /// The limit that ended the subscription, if any.
    pub(crate) limit: Option<Limit>,
}

/// The parts of an identity that a connection keeps.
type IdentityParts = (User, SessionKind, bool, Option<Scopes>, Binding, Option<i64>, Option<CommitMark>, Option<UserTag>);

/// The session values of the rules come from the kind and the MFA state of the identity (1c spec section 22a), whatever
/// the authenticator put in `user.session`: the rules, `ready.auth` and the fingerprint read one source. So `mfa` is
/// false for an impersonation session also when its row says that a second factor was proved (the ruling after Task
/// 30). The package and the reason of a package session come from `user.session`: the kind alone does not hold them,
/// and `session_user` drops them for any other kind.
fn identity_parts(identity: Identity) -> IdentityParts {
    let Identity { user, kind, mfa, scopes, binding, expires_at, mark, user_tag } = identity;
    let User { id, role, session } = user;
    let user = crate::auth::session_user(id, role, kind, mfa, session.package, session.reason);
    let mfa = user.session.mfa;
    (user, kind, mfa, scopes, binding, expires_at, mark, user_tag)
}

/// A wait that ends at the expiry of the connection's identity (an impersonation session).
type Expiry = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>;

/// Ends at the expiry of the connection; never when it has none.
async fn expired(expiry: &mut Option<Expiry>) {
    match expiry {
        Some(wait) => wait.await,
        None => std::future::pending().await,
    }
}

/// The state after `hello`.
pub(crate) struct Session {
    /// The id and role, read from `users` once, at `hello`. The session keeps this role until the
    /// connection ends: a change of the user's role reaches a new connection only. Part 1c
    /// (authentication) closes or refreshes the sessions of a user whose role changes.
    pub(crate) user: User,
    /// The kind of the session of the `hello` token.
    pub(crate) kind: SessionKind,
    /// The session or the API token of the `hello` token. A call takes it for the recheck of the caller before each of its
    /// writes: the recheck reads the row of the binding, which lives as long as the socket (the `hello` token can end
    /// first).
    pub(crate) binding: Binding,
    /// The scopes of an API token; `None` for a session (1c spec section 9.2).
    pub(crate) scopes: Option<Scopes>,
    /// The mark of each write of an impersonation session (1c spec section 21); `None` else.
    pub(crate) mark: Option<CommitMark>,
    /// The highest commit number that this connection has seen or that `ready` covered.
    pub(crate) last_commit: u64,
    /// The sequence number of `ready`. A `since` at or above it came from a frame of this connection, so it
    /// can take a delta also when the session is not resumed (spec section 12).
    ready_seq: u64,
    /// The `resumed` of `ready`: the `hello`'s `resume` was this session's fingerprint (the same
    /// database, schema version, user and role). When it is false, the server ignores every `since` below
    /// `ready_seq`.
    resumed: bool,
    subscriptions: BTreeMap<String, Subscription>,
    /// The live aggregates. An id is in `subscriptions` or here, never in both. Each counts against
    /// `MAX_SUBSCRIPTIONS` with the subscriptions, and against `MAX_AGGREGATES`.
    pub(crate) aggregates: BTreeMap<String, LiveAggregate>,
    /// The watches of change signals. An id is in one of `subscriptions`, `aggregates` and `watches` only, and each
    /// watch counts against `MAX_SUBSCRIPTIONS`.
    watches: BTreeMap<String, Watch>,
    /// The sum of `Subscription::rows` over `subscriptions`: at most `MAX_CONNECTION_ROWS`.
    rows: usize,
    /// The sum of the values of the key subscriptions (`KeySet::len`): at most `Limits::connection_key_values`.
    key_values: usize,
    /// The number that the next live aggregate takes (`LiveAggregate::generation`): a re-run's answer is for
    /// the aggregate of its id and number only, never for a later aggregate that took the same id.
    next_generation: u64,
    /// The `callResult` frames that wait for a commit, by the `seq` of the call: the answer of a call goes after the commit
    /// frame of its write (spec 8.3). `on_commit` releases an entry in key order once its commit frame is queued.
    held: BTreeMap<u64, Vec<ServerMessage>>,
    _registration: Registration,
}

impl Session {
    /// Removes a subscription or an aggregate, and frees its count of rows and its places.
    pub(crate) fn remove(&mut self, id: &str) {
        if let Some(subscription) = self.subscriptions.remove(id) {
            self.rows = self.rows.saturating_sub(subscription.rows);
            self.key_values = self.key_values.saturating_sub(subscription.keys.as_ref().map_or(0, KeySet::len));
        }
        self.aggregates.remove(id);
        debug_assert!(self.rows_hold(), "the row counts of the connection");
        debug_assert!(self.key_values_hold(), "the key value count of the connection");
    }

    /// The invariant of the key value count: the connection counts the sum of the values of its key
    /// subscriptions. Checked in debug builds after each change of a set.
    fn key_values_hold(&self) -> bool {
        let sum: usize = self.subscriptions.values().filter_map(|subscription| subscription.keys.as_ref()).map(KeySet::len).sum();
        sum == self.key_values
    }

    /// The invariant of the row counts: the connection counts the sum of its subscriptions' rows, and a key
    /// subscription counts the sum of the rows of its values (`KeySet::rows`). The rows of an `expanded`
    /// count nowhere. Checked in debug builds after each change of a count.
    fn rows_hold(&self) -> bool {
        let sum: usize = self.subscriptions.values().map(|subscription| subscription.rows).sum();
        sum == self.rows
            && self.subscriptions.values().all(|subscription| subscription.keys.as_ref().is_none_or(|set| set.rows() == subscription.rows))
    }

    /// What holds `id` (a subscription, an aggregate or a watch), or `None` when the id is free.
    fn holder(&self, id: &str) -> Option<&'static str> {
        if self.subscriptions.contains_key(id) {
            Some("subscription")
        } else if self.aggregates.contains_key(id) {
            Some("aggregate")
        } else if self.watches.contains_key(id) {
            Some("watch")
        } else {
            None
        }
    }

    /// The places that `MAX_SUBSCRIPTIONS` counts: the subscriptions, the aggregates and the watches.
    fn live(&self) -> usize {
        self.subscriptions.len() + self.aggregates.len() + self.watches.len()
    }

    /// The live subscriptions with `search`, which `Limits::search_subscriptions` counts.
    fn searches(&self) -> usize {
        self.subscriptions.values().filter(|subscription| subscription.search.is_some()).count()
    }

    /// The client's `since` when it may give a delta (spec section 12): the session is resumed, or `since` is
    /// at or above the `seq` of this connection's `ready`. The other conditions are checked by the query.
    fn resume_from(&self, since: Option<u64>) -> Option<u64> {
        since.filter(|since| self.resumed || *since >= self.ready_seq)
    }
}

/// A client frame that came while the connection was busy, kept in arrival order.
enum QueuedFrame {
    Text(String),
    /// A binary Yjs frame: it is handled in its turn (`Connection::on_binary`).
    Binary(bytes::Bytes),
}

/// The query that runs (or waits for its permit) while the connection keeps reading: one slot, taken by a
/// `sub`, an `agg` or the `add` of a `keys`. (The re-run of a live aggregate is not in this slot: see `Connection::rerun`.)
pub(crate) enum PendingQuery {
    // Boxed: one slot of the connection, so the enum stays small.
    Sub(Box<PendingSub>),
    Agg(Box<PendingAgg>),
    Keys(Box<PendingKeys>),
}

impl PendingQuery {
    /// The kind of the query, for the log.
    fn kind(&self) -> &'static str {
        match self {
            PendingQuery::Sub(_) => "sub",
            PendingQuery::Agg(_) => "agg",
            PendingQuery::Keys(_) => "keys",
        }
    }
}

/// The query of a `sub`, with what `Connection::finish_sub` needs to answer it.
pub(crate) struct PendingSub {
    id: String,
    collection: CollectionName,
    filter: Option<Expr>,
    definition: ferrobase_data::Collection,
    dependent: bool,
    /// The plan of a `sub` with `expand`; the subscription keeps it.
    plan: Option<ExpandPlan>,
    /// The key field and the values of a `sub` with `keys`; the subscription keeps them as its set.
    keys: Option<(KeyField, Vec<RowId>)>,
    /// The search of a `sub` with `search`; the subscription keeps it.
    search: Option<CheckedSearch>,
    span: Span,
    work: std::pin::Pin<Box<dyn std::future::Future<Output = SubResult> + Send>>,
}

/// The query of the `add` of a `keys`, with what `Connection::finish_keys` needs to answer it.
pub(crate) struct PendingKeys {
    sub: String,
    n: u64,
    /// The new values: they join the set with the answer.
    values: Vec<RowId>,
    span: Span,
    work: std::pin::Pin<Box<dyn std::future::Future<Output = KeysResult> + Send>>,
}

/// The answer to the `add` of a `keys`, before its frame.
enum KeysAnswer {
    /// Every row of the new values at `seq`, and the nodes of those rows for a subscription with a plan.
    Full { rows: Vec<Row>, seq: u64, nodes: Vec<NodeRows> },
    /// What changed after `since` for the new values (with the nodes of its rows, for a plan).
    Delta { since: u64, delta: Delta },
}

/// What the query of a `keys` gives.
type KeysResult = QueryOutcome<Result<KeysAnswer, QueryError>>;

/// What the query of a `keys` reads.
struct KeysQuery {
    key: KeyField,
    values: Vec<RowId>,
    /// The client's number, for the log.
    since: Option<u64>,
    /// The number to give a delta from, when the conditions of spec section 12 hold.
    resume_from: Option<u64>,
    /// Why there is no `resume_from` for a `since`, for the log.
    no_delta: &'static str,
    /// The plan of the subscription and the bounds of its read, as in `SubQuery`.
    plan: Option<(ExpandPlan, ExpandLimits)>,
}

/// The query of a `keys`, and of a `sub` with `keys`, on a blocking thread: a delta of the values from
/// `resume_from` when the server can give one, else all their rows. With a plan, either one reads the nodes
/// of its rows in the same read transaction.
fn answer_keys(database: &Database, user: &User, query: KeysQuery) -> Result<KeysAnswer, QueryError> {
    let KeysQuery { key, values, since, resume_from, no_delta, plan } = query;
    if let Some(since) = resume_from {
        let resume = match &plan {
            Some((plan, limits)) => database.query_keys_delta_expanded(user, &key, &values, since, plan, *limits)?,
            None => database.query_keys_delta(user, &key, &values, since)?,
        };
        match resume {
            Resume::Delta(delta) => return Ok(KeysAnswer::Delta { since, delta }),
            Resume::Refused(refusal) => {
                Span::current().record("no_delta", refusal.reason());
            }
        }
    } else if since.is_some() {
        Span::current().record("no_delta", no_delta);
    }
    match &plan {
        Some((plan, limits)) => database.query_keys_expanded(user, &key, &values, plan, *limits).map(|answer| KeysAnswer::Full {
            rows: answer.rows,
            seq: answer.seq,
            nodes: answer.nodes,
        }),
        None => database.query_keys(user, &key, &values).map(|Snapshot { rows, seq }| KeysAnswer::Full { rows, seq, nodes: Vec::new() }),
    }
}

/// The query of an `agg`, with what `Connection::finish_agg` needs to answer it.
pub(crate) struct PendingAgg {
    id: String,
    collection: CollectionName,
    filter: Option<Expr>,
    query: AggregateQuery,
    span: Span,
    work: std::pin::Pin<Box<dyn std::future::Future<Output = AggResult> + Send>>,
}

/// What a query that waits for a permit gives: `None` when the permits are closed, else the blocking
/// task's result.
pub(crate) type QueryOutcome<T> = Option<Result<T, tokio::task::JoinError>>;

/// What the query of a `sub` gives.
/// Takes all `total` permits of `permits` (the size that the hub gave it), waiting for those that a query
/// holds now. Taking only the free ones would leave free the permits that a running query gives back later.
#[cfg(feature = "test-support")]
async fn hold_every_permit(permits: &Arc<Semaphore>, total: usize) -> OwnedSemaphorePermit {
    let all = u32::try_from(total).expect("the permit count fits u32");
    permits.clone().acquire_many_owned(all).await.expect("the hub never closes its semaphore")
}

type SubResult = QueryOutcome<Result<Answer, QueryError>>;

/// What the query of an `agg` gives.
pub(crate) type AggResult = QueryOutcome<Result<AggregateSnapshot, QueryError>>;

/// The result of the pending query, of the kind of the pending slot.
enum QueryResult {
    Sub(SubResult),
    Agg(AggResult),
    Keys(KeysResult),
}

/// A commit whose feed queries wait for a permit of the change feed (`Hub::feed_permits`). While it waits,
/// the connection is busy, as with a pending query: it reads the socket (a `ping` gets its `pong`), and the
/// later commits and the frames of the client queue behind it. With the permit, `on_commit` runs its
/// queries one after the other on that permit and never waits for another (spec section 15, rule 1).
struct CommitWait {
    commit: Arc<Commit>,
    /// Ends with the permit; `None` when the hub closed its permits.
    permit: std::pin::Pin<Box<dyn std::future::Future<Output = Option<OwnedSemaphorePermit>> + Send>>,
}

/// Ends when the waiting commit has its permit; pending for ever when no commit waits.
async fn commit_permit(wait: &mut Option<CommitWait>) -> Option<OwnedSemaphorePermit> {
    match wait {
        Some(wait) => wait.permit.as_mut().await,
        None => std::future::pending().await,
    }
}

/// Ends when the pending query has its result; pending for ever when there is none.
async fn pending_result(pending: &mut Option<PendingQuery>) -> QueryResult {
    match pending {
        Some(PendingQuery::Sub(pending)) => QueryResult::Sub(pending.work.as_mut().await),
        Some(PendingQuery::Agg(pending)) => QueryResult::Agg(pending.work.as_mut().await),
        Some(PendingQuery::Keys(pending)) => QueryResult::Keys(pending.work.as_mut().await),
        None => std::future::pending().await,
    }
}

/// The work of a pending query of a connection: it takes a permit of `permits` (a tokio semaphore, which is
/// fair, so a query that finds none waits in the order of arrival), then runs `run` on a blocking thread.
/// The permit moves into the blocking task, so it is held exactly while the query runs, also when the
/// connection's task ends meanwhile. `counts` names the counters of its kind: the queries of `sub` and
/// `agg` take `SUB_QUERY_PERMITS` and count in `Hub::sub_queries`; the re-runs of live aggregates take
/// `AGGREGATE_QUERY_PERMITS` and count in `Hub::aggregate_reruns`.
pub(crate) fn permitted_query<T: Send + 'static>(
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

pub(crate) struct Connection {
    pub(crate) id: u64,
    pub(crate) hub: Arc<Hub>,
    pub(crate) session: Option<Session>,
    /// The state of a share connection after its `hello` (spec 2d section 14.5): it has no `session`. A connection has at
    /// most one of the two; with neither it has not sent `hello`.
    pub(crate) share: Option<ShareSession>,
    /// Set by `hello`; the task loop takes it.
    new_commits: Option<FeedReceiver>,
    /// `Feed::dropped` of the feed that the task loop took from `new_commits` (the same `hello` as its `closed`).
    dropped: Option<Arc<AtomicBool>>,
    /// The channel of the hub's commits for this connection, after `hello`.
    commits: Option<mpsc::Receiver<Arc<Commit>>>,
    /// The commits that came while a pending query (of a `sub`, an `agg` or a `keys`) waited for its permit or
    /// its query, or while a commit waited for a feed permit (`commit_wait`), and those that came while the
    /// queue was not empty, in order. They are handled one at a time after the answer or the waiting commit,
    /// before the queued frames of the client. At most `commit_buffer * QUEUE_FACTOR`.
    queued: VecDeque<Arc<Commit>>,
    /// The query (of a `sub`, an `agg` or a `keys`) whose permit or query the connection waits for.
    pub(crate) pending: Option<PendingQuery>,
    /// The commit whose feed queries wait for a permit; never together with `pending`.
    commit_wait: Option<CommitWait>,
    /// The re-run of a live aggregate that waits for its permit or runs: at most one for each connection. It
    /// does not make the connection busy: commits and client frames are handled as they come meanwhile.
    pub(crate) rerun: Option<Rerun>,
    /// The client frames (other than `ping`) that came while the connection was busy, in order. At most
    /// `rate_burst` of them; then the task stops reading the socket until they are handled.
    queued_frames: VecDeque<QueuedFrame>,
    /// Set when a change-feed query fails with a storage error: the task closes the socket and sends
    /// nothing more, so that the client reconnects and takes new snapshots.
    pub(crate) closing: bool,
    /// Set when the task must send a close frame with this code and reason after its frames, and then end.
    pub(crate) close_with: Option<(u16, &'static str)>,
    /// The calls in flight, each with its call id. The drop of the connection drops the set, which aborts them: the
    /// answer is lost, and the writes that committed stay (spec 8.2 step 9).
    calls: JoinSet<(String, CallAnswer)>,
    /// The ids of the calls in `calls`: an id is in use until its answer is taken.
    call_ids: HashSet<String>,
    /// The queue of the channel messages of this connection: the hub's table holds `Weak` links to it (plan ruling 16).
    channel_queue: Arc<ChannelQueue>,
    /// The live channel subscriptions, by `chsub` id. The drop of one removes it from the hub's table.
    pub(crate) channel_subs: HashMap<String, ChannelSubscription>,
    /// The `chsub` frames whose function rule runs, by id: the id is live until the decision ends or a `chunsub` of it.
    pending_channels: HashMap<String, PendingChannel>,
    /// The runs of the function rules: the `subscribe` rules of `pending_channels` and the `publish` rules of
    /// `channel_subs`, each with its `chsub` id, its number and its use. The drop of the connection drops the set, which
    /// aborts them.
    channel_rules: JoinSet<RuleEnd>,
    /// The end of the open window of change signals; `None` when no watch has a commit to tell.
    signal_due: Option<tokio::time::Instant>,
    /// The number of the next run in `channel_rules`.
    next_channel_rule: u64,
    /// The serial of the next channel subscription of this connection.
    next_channel_serial: u64,
    /// The places of the connection in the limits: the socket's from the upgrade, the user's from `hello`.
    places: Places,
    /// The place of the closing budget, from the close frame until the socket is dropped (`close`).
    close_place: Option<ClosePlace>,
    /// The wait for the expiry of the identity of `hello` (`Identity::expires_at`), on the authenticator's clock.
    expiry: Option<Expiry>,
    /// The message bucket of this connection.
    bucket: TokenBucket,
    /// The zero of the bucket's clock: the bucket gets the time since the connection began.
    began: std::time::Instant,
    /// The address of the client from the upgrade (`upgrade_on`); each call gets it. No frame changes it.
    client: Option<IpAddr>,
    /// The Yjs side: the binary bucket, the open documents, the transfers, and the binary frames to send.
    pub(crate) yjs: ConnYjs,
}

/// The text of a `chpub` over the publish rate of its subscription: over its bucket, or over the wait list of its
/// function rule.
const PUBLISH_RATE_MESSAGE: &str = "the subscription published more messages than the channel allows; send fewer";

/// The end of the run of a function rule: the `chsub` id, the number of the run, its use and its decision.
type RuleEnd = (String, u64, RuleUse, Result<bool, ErrorBody>);

/// A `chsub` whose function rule runs (spec 9.2 step 1).
struct PendingChannel {
    /// Its run: a decision is for the pending `chsub` of its id and number only, never for a later `chsub` that took the
    /// same id after a `chunsub`. The drop (at a `chunsub` of the id) cancels the run.
    rule: RuleRun,
    def: ChannelDef,
    key: Option<String>,
}

/// What holds `id` among the channel subscriptions of a connection (a live one, or one whose rule runs), or `None`.
fn channel_holder(
    subs: &HashMap<String, ChannelSubscription>,
    pending: &HashMap<String, PendingChannel>,
    id: &str,
) -> Option<&'static str> {
    (subs.contains_key(id) || pending.contains_key(id)).then_some("channel subscription")
}

/// Whether `key` (the text after the first `:` of a `chsub`) is a valid key: 1 to `MAX_CHANNEL_KEY_BYTES` bytes, with no
/// control character (spec 9.2 step 1), and with no U+2028 or U+2029, as an id (the key goes to server code and to logs).
fn channel_key_ok(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_CHANNEL_KEY_BYTES && !key.chars().any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
}

pub(crate) fn error(code: &str, message: impl Into<String>, id: Option<String>) -> ServerMessage {
    ServerMessage::Error { code: code.to_string(), message: message.into(), id, n: None, supported: None, limit: None }
}

/// `frame` (an `error`) with the limit that refused it or ended its subscription.
pub(crate) fn with_limit(mut frame: ServerMessage, limit: Option<Limit>) -> ServerMessage {
    if let ServerMessage::Error { limit: field, .. } = &mut frame {
        *field = limit;
    }
    frame
}

/// The limit of a query that failed: `limit` for `too_many_rows` of rows, `Limit::Search` for `too_many_rows` of a
/// search's budget (1d spec 8.7), none for every other failure. The answer to a frame passes `Limit::Answer`; a query
/// of the change feed passes `Limit::Subscription`, as there the rows of a live subscription grew past `Limits::snapshot_rows`.
pub(crate) fn query_limit(failure: &QueryError, limit: Limit) -> Option<Limit> {
    match failure {
        QueryError::TooManyRows { .. } => Some(limit),
        QueryError::SearchBudget { .. } => Some(Limit::Search),
        _ => None,
    }
}

/// The error that answers the `keys` frame `n` of the subscription `sub` (spec section 8): it carries both.
fn keys_error(code: &str, message: impl Into<String>, sub: String, n: u64) -> ServerMessage {
    ServerMessage::Error { code: code.to_string(), message: message.into(), id: Some(sub), n: Some(n), supported: None, limit: None }
}

/// Runs blocking database work on tokio's blocking pool, in the current span and with the current dispatcher (a
/// `TraceContext`), so that its events (and the writer thread's, which takes the context on) keep the connection's
/// context.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, tokio::task::JoinError> {
    let context = ferrobase_data::TraceContext::capture();
    ferrobase_spawn::spawn_blocking(move || context.run(work)).await
}

/// The random part of a request id when the system gives no random bytes: the count of `fallback` in the last 8 bytes.
fn fallback_random(fallback: &AtomicU64) -> [u8; 10] {
    let mut random = [0u8; 10];
    random[2..].copy_from_slice(&fallback.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    random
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

/// A read of `hello` (the user, the sequence number, the database id) that failed.
enum HelloRead {
    /// A stop round of the WAL ceiling stopped the read (spec 8.10): the client connects again.
    Stopped,
    /// Any other failure; the text is for the log only.
    Failed(String),
}

/// The message of `server_busy` for a `hello` whose read a stop round stopped.
const HELLO_BUSY_MESSAGE: &str = "the server is busy; connect again";
/// The message of `storage` for a `hello` whose read failed; the detail is in the log.
const HELLO_STORAGE_MESSAGE: &str = "the server could not read its data";

impl HelloRead {
    fn of(failure: &QueryError) -> HelloRead {
        match failure {
            QueryError::Stopped => HelloRead::Stopped,
            other => HelloRead::Failed(other.to_string()),
        }
    }

    /// The error frame for the client, with a fixed message; the detail goes to the log with `what`.
    fn frame(self, what: &str) -> ServerMessage {
        match self {
            HelloRead::Stopped => {
                tracing::warn!(read = what, "a stop round stopped a read of hello; the client gets server_busy");
                error("server_busy", HELLO_BUSY_MESSAGE, None)
            }
            HelloRead::Failed(detail) => {
                tracing::error!(read = what, error = %detail, "a read of hello failed");
                error("storage", HELLO_STORAGE_MESSAGE, None)
            }
        }
    }
}

/// The message of `too_many_rows` when the subscriptions of a connection would hold more than `MAX_CONNECTION_ROWS` rows.
fn connection_rows_message() -> String {
    format!("the subscriptions of a connection hold at most {MAX_CONNECTION_ROWS} snapshot rows; send unsub for one first")
}

/// The refusal of a `sub` that would take its connection past `MAX_CONNECTION_ROWS`; nothing is kept.
fn too_many_connection_rows(id: String) -> Vec<ServerMessage> {
    let message = connection_rows_message();
    record_failure("too_many_rows", &message);
    vec![with_limit(error("too_many_rows", message, Some(id)), Some(Limit::Connection))]
}

/// The refusal of a frame with `code` and `message`, which carries `id` (the id of a `sub`, or the subscription
/// of a `keys`) and the `limit` that refused it, if any; it is recorded and logged as any failure.
fn refuse(code: &str, message: String, id: &str, limit: Option<Limit>) -> Vec<ServerMessage> {
    record_failure(code, &message);
    vec![with_limit(error(code, message, Some(id.to_string())), limit)]
}

/// The rows of all nodes of an `expanded`, for the log; 0 for none.
fn node_rows(expanded: Option<&[crate::protocol::ExpandedNode]>) -> usize {
    expanded.unwrap_or_default().iter().map(|node| node.rows.len()).sum()
}

/// The refusal of the `keys` frame `n` of the subscription `sub`, as `refuse` (with the frame's `n`).
fn refuse_keys(code: &str, message: String, sub: String, n: u64, limit: Option<Limit>) -> Vec<ServerMessage> {
    record_failure(code, &message);
    vec![with_limit(keys_error(code, message, sub, n), limit)]
}

/// A `keys` as it came.
struct KeysRequest {
    sub: String,
    n: u64,
    add: Option<Vec<String>>,
    remove: Option<Vec<String>>,
    since: Option<u64>,
}

/// The key field and the values of a `sub` with `keys`, checked: the field is a field name (checked before the
/// schema, so that no message repeats a long text of the client) that may be a key (`Schema::key_field`), and
/// the values are ULIDs, at least one, within the limits of a set. A value given twice counts once.
///
/// # Errors
///
/// The message of `invalid_keys`.
fn key_request(
    database: &Database,
    collection: &CollectionName,
    spec: &KeySpec,
    limits: SetLimits,
) -> Result<(KeyField, Vec<RowId>), Refused> {
    if !field_name_ok(&spec.field) {
        return Err(Refused::invalid(FIELD_NAME_MESSAGE));
    }
    let key = database
        .schema()
        .key_field(collection, &spec.field)
        .map_err(|failure| Refused::invalid(QueryError::InvalidKey(failure).to_string()))?;
    let values = parse_values(&spec.field, &spec.values)?;
    if values.is_empty() {
        return Err(Refused::invalid("a sub with keys needs at least one value"));
    }
    KeySet::check_new(&values, limits)?;
    Ok((key, values))
}

/// What `checked_search` reads of a `sub` beside its search: whether it has `keys` and `expand`, and its order.
struct SearchRequest<'a> {
    keys: bool,
    expand: bool,
    order: &'a Order,
}

/// The checks of a `sub` with `search` (1d spec 8.1, 10.4 and 15), in this order: its shape (`invalid_search`), the
/// searches of the session (`too_many_subscriptions` at `max`), then the search itself (`Collection::checked_search`). A
/// shape error is a `SearchError::Shape` through `QueryError::InvalidSearch`, so one path makes each `invalid_search`.
///
/// # Errors
///
/// The code and the message of the refusal. No message holds the search text.
fn checked_search(
    request: SearchRequest<'_>,
    session: &Session,
    max: usize,
    definition: &ferrobase_data::Collection,
    collection: &CollectionName,
    spec: &SearchSpec,
) -> Result<CheckedSearch, (&'static str, String)> {
    let SearchRequest { keys, expand, order } = request;
    let shape = if keys {
        Some("a sub with search has no keys")
    } else if expand {
        Some("a sub with search has no expand")
    } else if order.until.is_some() {
        Some("a sub with search has no until")
    } else if order.terms.is_none() || order.limit.is_none() {
        Some(NEEDS_ORDER_AND_LIMIT)
    } else {
        None
    };
    let invalid = |failure: SearchError| {
        let failure = QueryError::InvalidSearch(failure);
        (failure.code(), failure.to_string())
    };
    if let Some(message) = shape {
        return Err(invalid(SearchError::Shape(message)));
    }
    if session.searches() >= max {
        return Err((
            "too_many_subscriptions",
            format!("a connection holds at most {max} subscriptions with search; send unsub for one first"),
        ));
    }
    definition.checked_search(collection, spec).map_err(invalid)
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
    /// The hub's database; else the `storage` error to send (boxed: a frame is large, and this path is rare).
    fn database(&self) -> Result<Arc<Database>, Box<ServerMessage>> {
        self.hub.database.get().cloned().ok_or_else(|| Box::new(error("storage", "the server has no database", None)))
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

    /// True after a `hello` that passed: of a user (`session`) or of a share (`share`).
    pub(crate) fn ready(&self) -> bool {
        self.session.is_some() || self.share.is_some()
    }

    async fn on_text(&mut self, text: &str) -> Vec<ServerMessage> {
        // The version of a first `hello` decides before the strict parse: a newer client's `hello` may
        // have fields that this version does not know. A second `hello` goes to the strict parse.
        if !self.ready() {
            match hello_protocol(text) {
                Some(HelloProtocol::Invalid) => return self.refuse_protocol("a protocol that is not a version number".into()),
                Some(HelloProtocol::Version(protocol)) if !(MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&protocol) => {
                    return self.refuse_protocol(format!("protocol {protocol}"));
                }
                Some(HelloProtocol::Version(_)) | None => {}
            }
        }
        let message = match ferrobase_json::from_str::<ClientMessage>(text) {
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
        // A share connection refuses `unsub`, `chunsub` and `unwatch` with an answer, so only its `ping` is free.
        let free = (self.session.is_some()
            && matches!(
                message,
                ClientMessage::Unsub { .. } | ClientMessage::ChUnsub { .. } | ClientMessage::Unwatch { .. } | ClientMessage::Ping {}
            ))
            || (self.share.is_some() && matches!(message, ClientMessage::Ping {}));
        if !free && !self.take_token() {
            return vec![self.refuse_rate(text)];
        }
        // An error that answers a `keys` frame carries its `n` (spec section 8).
        let keys_n = if let ClientMessage::Keys { n, .. } = &message { Some(*n) } else { None };
        if let ClientMessage::Sub { id, .. }
        | ClientMessage::Agg { id, .. }
        | ClientMessage::Unsub { id }
        | ClientMessage::Write { id, .. }
        | ClientMessage::Call { id, .. }
        | ClientMessage::ChSub { id, .. }
        | ClientMessage::ChUnsub { id }
        | ClientMessage::ChPub { id, .. }
        | ClientMessage::Watch { id, .. }
        | ClientMessage::Unwatch { id }
        | ClientMessage::Token { id }
        | ClientMessage::Keys { sub: id, .. } = &message
            && id.len() > MAX_ID_BYTES
        {
            record_failure("invalid_message", "an id that is too long");
            let mut refusal = error("invalid_message", format!("an id has at most {MAX_ID_BYTES} bytes"), None);
            if let ServerMessage::Error { n, .. } = &mut refusal {
                *n = keys_n;
            }
            return vec![refusal];
        }
        // An id goes into the log (the span of its frame) and back to the client: a control character in it could
        // start a new line of the log or send a terminal command (review 4 of 3a, item 3). It is refused, and not echoed.
        if let ClientMessage::Sub { id, .. }
        | ClientMessage::Agg { id, .. }
        | ClientMessage::Unsub { id }
        | ClientMessage::Write { id, .. }
        | ClientMessage::Call { id, .. }
        | ClientMessage::ChSub { id, .. }
        | ClientMessage::ChUnsub { id }
        | ClientMessage::ChPub { id, .. }
        | ClientMessage::Watch { id, .. }
        | ClientMessage::Unwatch { id }
        | ClientMessage::Keys { sub: id, .. } = &message
            && id.chars().any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
        {
            record_failure("invalid_message", "an id with a control character");
            let mut refusal = error("invalid_message", "an id cannot hold a control character", None);
            if let ServerMessage::Error { n, .. } = &mut refusal {
                *n = keys_n;
            }
            return vec![refusal];
        }
        if !self.ready() && !matches!(message, ClientMessage::Hello { .. }) {
            let id = match &message {
                ClientMessage::Sub { id, .. }
                | ClientMessage::Agg { id, .. }
                | ClientMessage::Unsub { id }
                | ClientMessage::Write { id, .. }
                | ClientMessage::Call { id, .. }
                | ClientMessage::ChSub { id, .. }
                | ClientMessage::ChUnsub { id }
                | ClientMessage::ChPub { id, .. }
                | ClientMessage::Watch { id, .. }
                | ClientMessage::Unwatch { id }
                | ClientMessage::Token { id }
                | ClientMessage::Keys { sub: id, .. } => Some(id.clone()),
                ClientMessage::Hello { .. } | ClientMessage::Ping {} => None,
            };
            return vec![ServerMessage::Error {
                code: "not_ready".into(),
                message: "send hello first".into(),
                id,
                n: keys_n,
                supported: None,
                limit: None,
            }];
        }
        if let Some(refusal) = self.share_refusal(&message, keys_n) {
            return vec![refusal];
        }
        if let Some(refusal) = self.scope_refusal(&message, keys_n) {
            return vec![refusal];
        }
        if let Some(refusal) = self.actor_refusal(&message, keys_n).await {
            return refusal;
        }
        match message {
            ClientMessage::Hello { protocol, token, share, schema_version, build, platform, resume } => {
                let span = Span::current();
                span.record("protocol", protocol);
                // For the log only; a client's text is cut and cleaned, as a user id is.
                if let Some(build) = &build {
                    span.record("client.build", shown(build));
                }
                if let Some(schema_version) = &schema_version {
                    span.record("client.schema_version", shown(schema_version));
                }
                self.hello(protocol, HelloCredential { token, share }, resume, HelloFields { schema_version, build, platform }).await
            }
            // The token is never logged.
            ClientMessage::Token { id } => self.token(id).instrument(tracing::debug_span!("token", code = Empty)).await,
            ClientMessage::Sub { id, collection, r#where, keys, order_by, limit, until, since, expand, search } => {
                // The until value is never logged; only the number of terms and whether there is a limit.
                // Of `expand`, only the number of paths, then of nodes and of their rows. Of a search, never the
                // text: only that there is one, and the numbers of its terms and snippets (after the check).
                let terms = order_by.as_ref().map_or(0, Vec::len);
                // The id and the address are the client's text: the text log of the binary quotes and escapes each
                // field (`ferrobase::log_format`), so that they cannot forge a field of a line of the log.
                let span = tracing::debug_span!(
                    "sub",
                    id = %id,
                    collection = %collection,
                    terms,
                    limit = limit.is_some(),
                    since = since,
                    paths = expand.as_ref().map(Vec::len),
                    key_values = keys.as_ref().map(|keys| keys.values.len()),
                    search = search.is_some(),
                    search.terms = Empty,
                    search.snippets = Empty,
                    nodes = Empty,
                    node_rows = Empty,
                    answer = Empty,
                    no_delta = Empty,
                    open = Empty,
                    rows = Empty,
                    deletes = Empty,
                    seq = Empty,
                    code = Empty
                );
                let order = Order { terms: order_by, limit, until };
                let request = SubRequest { id, address: collection, filter: r#where, keys, since, expand, search };
                // A refusal answers at once; a query becomes the pending `sub`, which the task loop waits for.
                span.in_scope(|| self.subscribe(request, order, span.clone()))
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
            ClientMessage::Keys { sub, n, add, remove, since } => {
                // Of the values, only their numbers are logged.
                let span = tracing::debug_span!(
                    "keys",
                    sub = %sub,
                    n,
                    add = add.as_ref().map(Vec::len),
                    remove = remove.as_ref().map(Vec::len),
                    since = since,
                    new = Empty,
                    answer = Empty,
                    no_delta = Empty,
                    rows = Empty,
                    deletes = Empty,
                    seq = Empty,
                    code = Empty
                );
                let request = KeysRequest { sub, n, add, remove, since };
                span.in_scope(|| self.keys(request, span.clone()))
            }
            ClientMessage::Ping {} => vec![ServerMessage::Pong],
            ClientMessage::Unsub { id } => {
                if let Some(session) = self.session.as_mut() {
                    session.remove(&id);
                }
                Vec::new()
            }
            ClientMessage::Write { id, key, ops } => {
                // The key is never logged; the id is the client's text, which the text log quotes and escapes.
                let span = tracing::debug_span!("write", id = %id, ops = ops.len(), request_id = Empty, seq = Empty, code = Empty);
                self.write(id, key, ops).instrument(span).await
            }
            ClientMessage::Call { id, name, args } => {
                // The arguments are never logged; the id and the name are the client's text, cut and quoted.
                let span = tracing::debug_span!("call", id = %id, name = %shown(&name), request_id = Empty, code = Empty);
                span.in_scope(|| self.call(id, name, args))
            }
            ClientMessage::ChSub { id, channel } => {
                // The key is never logged, only whether there is one; the id and the name are the client's text, cut and
                // quoted.
                let name = channel.split_once(':').map_or(channel.as_str(), |(name, _)| name);
                let span = tracing::debug_span!("chsub", id = %id, channel = %shown(name), key = channel.contains(':'), code = Empty);
                self.channel_subscribe(id, &channel).instrument(span).await
            }
            ClientMessage::ChUnsub { id } => {
                self.channel_unsubscribe(&id);
                Vec::new()
            }
            ClientMessage::ChPub { id, data } => {
                // The data is never logged; the id is the client's text, cut and quoted.
                let span = tracing::debug_span!("chpub", id = %shown(&id), code = Empty);
                self.channel_publish(id, data).instrument(span).await
            }
            ClientMessage::Watch { id, collections } => {
                // The names are never logged, only their number; the id is the client's text, cut and quoted.
                let span = tracing::debug_span!("watch", id = %shown(&id), names = collections.len(), code = Empty);
                span.in_scope(|| self.watch(id, &collections))
            }
            ClientMessage::Unwatch { id } => {
                if let Some(session) = self.session.as_mut() {
                    session.watches.remove(&id);
                }
                Vec::new()
            }
        }
    }

    /// A `chsub` (spec 9.2 step 1, plan ruling 10): the id must be free in the space of `sub`, `agg` and `chsub`, the
    /// channel must exist, the key must fit (a row id for a row rule), and the connection must hold fewer than
    /// `max_channels` channel subscriptions (those whose rule runs count too). Then the `subscribe` rule decides: `signedIn`
    /// passes, a row rule runs the check of the row now, and a function rule runs as a future of the connection, whose
    /// decision comes through `serve` (`channel_decided`). A pass adds the subscription to the hub's table and sends
    /// `chready`.
    async fn channel_subscribe(&mut self, id: String, text: &str) -> Vec<ServerMessage> {
        let Some(session) = self.session.as_ref() else {
            return vec![error("not_ready", "send hello first", Some(id))];
        };
        if session.holder(&id).or_else(|| channel_holder(&self.channel_subs, &self.pending_channels, &id)).is_some() {
            return Connection::channel_refusal(id, "id_in_use", "a subscription with this id is live");
        }
        let (name, key) = match text.split_once(':') {
            Some((name, key)) => (name, Some(key)),
            None => (text, None),
        };
        let service = self.hub.channels();
        let Some(def) = service.channel(name) else {
            return Connection::channel_refusal(id, "unknown_channel", "the server has no channel of this name");
        };
        if key.is_some_and(|key| !channel_key_ok(key)) {
            let message = format!("a channel key has 1 to {MAX_CHANNEL_KEY_BYTES} bytes and no control character");
            return Connection::channel_refusal(id, "invalid_channel_key", &message);
        }
        if matches!(def.subscribe, ChannelRule::Row { .. }) && !key.is_some_and(is_ulid) {
            return Connection::channel_refusal(id, "invalid_channel_key", "the key of this channel is a row id");
        }
        if self.channel_subs.len() + self.pending_channels.len() >= self.hub.limits.max_channels {
            let message =
                format!("a connection holds at most {} channel subscriptions; send chunsub for one first", self.hub.limits.max_channels);
            return Connection::channel_refusal(id, "too_many_channels", &message);
        }
        let key = key.map(str::to_string);
        let user = session.user.clone();
        match def.subscribe.clone() {
            ChannelRule::SignedIn => self.add_channel(id, def, key),
            ChannelRule::Row { collection, operation } => {
                // Checked above: a row rule has a key that is a row id.
                let row_id = key.clone().unwrap_or_default();
                match Connection::row_rule_passes(self.hub.database.get().cloned(), user, collection, operation, row_id).await {
                    Ok(true) => self.add_channel(id, def, key),
                    Ok(false) => Connection::channel_refusal(id, "not_allowed", "the user may not subscribe to this channel"),
                    Err(failure) => Connection::rule_failure(id, failure, "chsub"),
                }
            }
            ChannelRule::Function { .. } => {
                let Some((run, abort)) = self.start_rule(&id, &def.name, key.clone(), RuleUse::Subscribe) else {
                    return Connection::channel_refusal(id, "not_allowed", "the user may not subscribe to this channel");
                };
                self.pending_channels.insert(id, PendingChannel { rule: RuleRun::new(run, abort), def, key });
                Vec::new()
            }
        }
    }

    /// Starts the function rule of `channel` for `rule`, for the frame `id` of this connection: its decision comes through
    /// `serve` (`channel_decided`) with the returned number. `None` when the call of the service panicked: the rule
    /// refuses then, as a rule that throws, and the connection lives. A panic of the rule's future is caught too, and is an
    /// error. Call it only with a session.
    fn start_rule(&mut self, id: &str, channel: &str, key: Option<String>, rule: RuleUse) -> Option<(u64, tokio::task::AbortHandle)> {
        let session = self.session.as_ref()?;
        let request = RuleRequest {
            channel: channel.to_string(),
            key,
            rule,
            user: session.user.clone(),
            scopes: session.scopes,
            mark: session.mark.clone(),
            binding: session.binding.clone(),
            request_id: self.hub.request_id(),
        };
        let service = self.hub.channels();
        let Ok(future) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| service.decide(request))) else {
            tracing::error!(id = %shown(id), "the channel service panicked at the start of a rule");
            return None;
        };
        let running = std::panic::AssertUnwindSafe(future).catch_unwind();
        let run = self.next_channel_rule;
        self.next_channel_rule += 1;
        let task_id = id.to_string();
        // The task runs in the current span (the connection, in the `org` span of its org).
        let abort = ferrobase_spawn::spawn_in(&mut self.channel_rules, async move {
            let decision = running.await.unwrap_or_else(|_| {
                tracing::error!(id = %shown(&task_id), "the future of a channel rule panicked");
                Err(ErrorBody::new("server_error", "the rule failed".into()))
            });
            (task_id, run, rule, decision)
        });
        Some((run, abort))
    }

    /// The check of a row rule: whether `user` passes the rule of `operation` on the row `row_id` of `collection` (a row
    /// that does not exist, or that the user cannot read, does not pass). `Err` is the code of a failure of the check:
    /// `server_busy` or `storage`. It takes the hub's database (`None` when it has none), not the connection, so that its
    /// future holds no reference to the connection.
    async fn row_rule_passes(
        database: Option<Arc<Database>>,
        user: User,
        collection: CollectionName,
        operation: RowCan,
        row_id: String,
    ) -> Result<bool, &'static str> {
        let Some(database) = database else {
            return Err("storage");
        };
        let row = Row::from([("id".to_string(), Value::Text(row_id))]);
        let operation = operation.check_operation();
        match blocking(move || database.check(&user, operation, &collection, &row, None)).await {
            Ok(Ok(passes)) => Ok(passes),
            Ok(Err(WriteError::Busy)) => Err("server_busy"),
            Ok(Err(failure)) => {
                tracing::warn!(error = %failure, "the row rule of a channel failed");
                Err("storage")
            }
            Err(failure) => {
                tracing::error!(error = %failure, "the check of the row rule of a channel did not end");
                Err("storage")
            }
        }
    }

    /// The refusal of the frame `frame` (`chsub` or `chpub`) whose row rule could not be checked (`failure` of
    /// [`Connection::row_rule_passes`]).
    fn rule_failure(id: String, failure: &str, frame: &str) -> Vec<ServerMessage> {
        if failure == "server_busy" {
            return Connection::channel_refusal(id, failure, &format!("the server is busy; send {frame} again"));
        }
        Connection::channel_refusal(id, "storage", "the server could not check the rule of the channel")
    }

    /// Adds the channel subscription `id` to the connection and to the hub's table, and answers `chready`.
    fn add_channel(&mut self, id: String, def: ChannelDef, key: Option<String>) -> Vec<ServerMessage> {
        let serial = self.next_channel_serial;
        self.next_channel_serial += 1;
        let bucket = (self.hub.limits.channel_publish_per_second, self.hub.bucket_time());
        let subscription = ChannelSubscription::new(&self.hub.channel_table, (self.id, &id, serial), def, key, &self.channel_queue, bucket);
        self.channel_subs.insert(id.clone(), subscription);
        vec![ServerMessage::ChReady { id }]
    }

    /// The end of the run of a function rule. A run that a `chunsub` (or the end of a subscription) ended sends nothing:
    /// its task was aborted, or its number is no longer the one that waits.
    fn channel_decided(&mut self, ended: Result<RuleEnd, tokio::task::JoinError>) -> Vec<ServerMessage> {
        let (id, run, rule, decision) = match ended {
            Ok(ended) => ended,
            Err(failure) => {
                // Only an abort ends a run with no answer (the rule's own panic is caught): a `chunsub` or the end of the
                // connection.
                tracing::debug!(cancelled = failure.is_cancelled(), "a channel rule ended with no decision");
                return Vec::new();
            }
        };
        let passes = decision.unwrap_or_else(|body| {
            tracing::debug!(rule.code = %body.code, "the function rule of a channel failed");
            false
        });
        match rule {
            RuleUse::Subscribe => self.subscribe_decided(id, run, passes),
            RuleUse::Publish => self.publish_decided(&id, run, passes),
        }
    }

    /// The decision of the `subscribe` rule of a pending `chsub`: `chready` when it passes, else `not_allowed`.
    fn subscribe_decided(&mut self, id: String, run: u64, passes: bool) -> Vec<ServerMessage> {
        // The number guards a narrow window: the run ended but was not yet joined when a `chunsub` came (its abort then
        // does nothing) and a new `chsub` took the same id. This decision is of the old run; it must not answer the new one.
        let (id, pending) = match self.pending_channels.entry(id) {
            std::collections::hash_map::Entry::Occupied(entry) if entry.get().rule.run == run => entry.remove_entry(),
            _ => return Vec::new(),
        };
        if passes {
            return self.add_channel(id, pending.def, pending.key);
        }
        Connection::channel_refusal(id, "not_allowed", "the user may not subscribe to this channel")
    }

    /// The decision of the `publish` function rule of the subscription `id` (plan ruling 13): when it passes, the `chpub`
    /// frames that waited go out in order and later ones need no decision; else each of them gets `not_allowed`, and so does
    /// each later one. The decision holds for the life of the subscription.
    fn publish_decided(&mut self, id: &str, run: u64, passes: bool) -> Vec<ServerMessage> {
        let Some(subscription) = self.channel_subs.get_mut(id) else { return Vec::new() };
        let waiting = match &mut subscription.publish {
            PublishState::Deciding(waiting_run, waiting) if waiting_run.run == run => std::mem::take(waiting),
            _ => return Vec::new(),
        };
        subscription.publish = if passes { PublishState::Allowed } else { PublishState::Refused };
        if !passes {
            return waiting.iter().flat_map(|_| Connection::publish_refused(id.to_string())).collect();
        }
        for data in waiting {
            self.publish_now(id, data);
        }
        Vec::new()
    }

    /// The refusal of a `chpub` by the `publish` rule.
    fn publish_refused(id: String) -> Vec<ServerMessage> {
        Connection::channel_refusal(id, "not_allowed", "the user may not publish to this channel")
    }

    /// Publishes `data` from the subscription `id`, whose checks passed: `from` is the user of the connection (spec 9.2
    /// step 3), and the subscription itself does not get it.
    fn publish_now(&self, id: &str, data: serde_json::Value) {
        // A connection that the hub dropped publishes nothing: the `chpub` frames that waited for a function rule's
        // decision (handled in a later turn) would else reach the other subscribers after the revoke returned. They are
        // discarded; the next turn closes with the hub's code.
        if self.dropped.as_deref().is_some_and(|dropped| dropped.load(Ordering::SeqCst)) {
            return;
        }
        let (Some(session), Some(subscription)) = (self.session.as_ref(), self.channel_subs.get(id)) else { return };
        let from = Some(session.user.id.as_str().to_string());
        self.hub.publish(&subscription.channel, subscription.key.as_deref(), data, from, Some((self.id, id.to_string())));
    }

    /// A `chpub` (spec 9.2 step 3, plan ruling 13): the id must be a live channel subscription (`not_subscribed`), the JSON
    /// text of `data` must fit the channel's `maxBytes` (`message_too_large`), the subscription's bucket must have a token
    /// (`rate_limited`), and the `publish` rule must pass (`not_allowed`): none refuses; `signedIn` passes; a row rule
    /// checks the row of the key at each `chpub`; a function rule runs once, at the first `chpub`, and the later ones wait
    /// behind it in order. A publish that passes has no answer.
    async fn channel_publish(&mut self, id: String, data: serde_json::Value) -> Vec<ServerMessage> {
        let Some(session) = self.session.as_ref() else {
            return vec![error("not_ready", "send hello first", Some(id))];
        };
        let user = session.user.clone();
        let now = self.hub.bucket_time();
        let default_bytes = self.hub.limits.channel_message_bytes;
        let default_rate = self.hub.limits.channel_publish_per_second;
        let Some(subscription) = self.channel_subs.get_mut(&id) else {
            return Connection::channel_refusal(id, "not_subscribed", "the id is not a live channel subscription");
        };
        let max_bytes = subscription.def.max_bytes.unwrap_or(default_bytes);
        // A `Value` always serializes; a failure counts as too large.
        let bytes = serde_json::to_vec(&data).map_or(usize::MAX, |text| text.len());
        if bytes > max_bytes {
            let message = format!("the data of a message of this channel has at most {max_bytes} bytes of JSON text");
            return Connection::channel_refusal(id, "message_too_large", &message);
        }
        if !subscription.bucket.try_take(now) {
            return Connection::channel_refusal(id, "rate_limited", PUBLISH_RATE_MESSAGE);
        }
        // The wait list of a function rule holds at most the burst of the bucket (two times the rate), also when the rule
        // runs long and the bucket fills again meanwhile.
        let rate = subscription.def.publish_per_second.unwrap_or(default_rate);
        let wait_bound = usize::try_from(rate.saturating_mul(2)).unwrap_or(usize::MAX);
        match subscription.def.publish.clone() {
            None => Connection::publish_refused(id),
            Some(ChannelRule::SignedIn) => {
                self.publish_now(&id, data);
                Vec::new()
            }
            Some(ChannelRule::Row { collection, operation }) => {
                let Some(row_id) = subscription.key.clone().filter(|key| is_ulid(key)) else {
                    return Connection::publish_refused(id);
                };
                match Connection::row_rule_passes(self.hub.database.get().cloned(), user, collection, operation, row_id).await {
                    Ok(true) => {
                        self.publish_now(&id, data);
                        Vec::new()
                    }
                    Ok(false) => Connection::publish_refused(id),
                    Err(failure) => Connection::rule_failure(id, failure, "chpub"),
                }
            }
            Some(ChannelRule::Function { .. }) => match &mut subscription.publish {
                PublishState::Allowed => {
                    self.publish_now(&id, data);
                    Vec::new()
                }
                PublishState::Refused => Connection::publish_refused(id),
                PublishState::Deciding(_, waiting) if waiting.len() >= wait_bound => {
                    Connection::channel_refusal(id, "rate_limited", PUBLISH_RATE_MESSAGE)
                }
                PublishState::Deciding(_, waiting) => {
                    waiting.push_back(data);
                    Vec::new()
                }
                PublishState::Unchecked => {
                    let (channel, key) = (subscription.channel.clone(), subscription.key.clone());
                    let Some((run, abort)) = self.start_rule(&id, &channel, key, RuleUse::Publish) else {
                        if let Some(subscription) = self.channel_subs.get_mut(&id) {
                            subscription.publish = PublishState::Refused;
                        }
                        return Connection::publish_refused(id);
                    };
                    if let Some(subscription) = self.channel_subs.get_mut(&id) {
                        subscription.publish = PublishState::Deciding(RuleRun::new(run, abort), VecDeque::from([data]));
                    }
                    Vec::new()
                }
            },
        }
    }

    /// The channel messages of the queue as frames: a message of a subscription that ended in between is dropped.
    fn channel_frames(&self) -> Vec<ServerMessage> {
        let subs = &self.channel_subs;
        self.channel_queue.drain(|id, serial| subs.get(id).is_some_and(|subscription| subscription.serial == serial))
    }

    /// The frames of one turn, with the queued channel messages before the first `callResult` (see
    /// [`channel_frames_before_results`]).
    fn with_channel_frames_first(&self, outgoing: Vec<ServerMessage>) -> Vec<ServerMessage> {
        let gate = ChannelGate {
            commits_queued: !self.queued.is_empty(),
            commit_waits: self.commit_wait.is_some(),
            closes: self.close_with.is_some(),
        };
        channel_frames_before_results(outgoing, gate, || self.channel_frames())
    }

    /// A `chunsub`: ends the channel subscription `id` (its drop removes it from the hub's table and cancels a run of its
    /// `publish` rule), or cancels the run of its `subscribe` rule (the drop of its `RuleRun`). An unknown id is ignored,
    /// as at `unsub`.
    fn channel_unsubscribe(&mut self, id: &str) {
        self.channel_subs.remove(id);
        self.pending_channels.remove(id);
    }

    /// `Hub::on_rules`: a read rule that follows the audit set changed. A connection that holds a subscription, an aggregate
    /// or a pending `sub` or `agg` on such a collection closes after this turn with 1012 `rules_changed`, so that its client
    /// takes snapshots under the new rule. Another connection stays.
    fn rules_changed(&mut self) {
        let (Some(session), Some(database)) = (self.session.as_ref(), self.hub.database.get()) else { return };
        let schema = database.schema();
        let follows = |collection: &CollectionName| {
            schema.collections.get(collection).and_then(|c| c.rules.read.as_ref()).is_some_and(RowRule::holds_audit_target)
        };
        let pending = match &self.pending {
            Some(PendingQuery::Sub(pending)) => Some(&pending.collection),
            Some(PendingQuery::Agg(pending)) => Some(&pending.collection),
            Some(PendingQuery::Keys(_)) | None => None,
        };
        let holds = session.subscriptions.values().any(|subscription| follows(&subscription.collection))
            || session.aggregates.values().any(|aggregate| follows(aggregate.collection()))
            || pending.is_some_and(follows);
        if holds {
            tracing::debug!("a read rule changed; a connection that reads its collection closes and takes snapshots");
            self.close_with = Some((CLOSE_SERVICE_RESTART, RULES_CHANGED));
        }
    }

    /// `Hub::recheck_channel_defs` (plan 2d-2, ruling AF): each channel subscription whose channel the service no longer
    /// has, or has with another definition, ends with `chclosed` and `channel_changed`; each `chsub` that waits for its
    /// function rule under such a definition ends with an `error` of that code (the drop of its `RuleRun` cancels the run).
    /// A subscription whose definition is the same stays. The drop of an ended subscription removes it from the hub's
    /// table, and `channel_frames` drops the messages that its queue still holds.
    fn recheck_channel_defs(&mut self) -> Vec<ServerMessage> {
        let service = self.hub.channels();
        let changed = |name: &str, def: &ChannelDef| service.channel(name).as_ref() != Some(def);
        let mut ended: Vec<String> = self
            .channel_subs
            .iter()
            .filter(|(_, subscription)| changed(&subscription.channel, &subscription.def))
            .map(|(id, _)| id.clone())
            .collect();
        let mut waiting: Vec<String> = self
            .pending_channels
            .iter()
            .filter(|(_, pending)| changed(&pending.def.name, &pending.def))
            .map(|(id, _)| id.clone())
            .collect();
        // One order for the frames of one recheck.
        ended.sort();
        waiting.sort();
        let mut out = Vec::new();
        for id in ended {
            self.channel_subs.remove(&id);
            tracing::debug!(id = %shown(&id), "a changed channel closed a channel subscription");
            out.push(ServerMessage::ChClosed { id, code: CHANNEL_CHANGED.to_string(), message: CHANNEL_CHANGED_MESSAGE.to_string() });
        }
        for id in waiting {
            self.pending_channels.remove(&id);
            out.extend(Connection::channel_refusal(id, CHANNEL_CHANGED, CHANNEL_CHANGED_MESSAGE));
        }
        out
    }

    /// The refusal of a `chsub` or a `chpub` as an `error` with the frame's id.
    fn channel_refusal(id: String, code: &str, message: &str) -> Vec<ServerMessage> {
        record_failure(code, message);
        vec![error(code, message, Some(id))]
    }

    /// The refusal of a `call` after the checks of the frame, as a `callResult` with `ok: false` and the call's id.
    fn call_refusal(id: String, code: &str, message: &str) -> Vec<ServerMessage> {
        record_failure(code, message);
        vec![ServerMessage::CallResult { id, ok: false, value: None, seq: None, error: Some(ErrorBody::new(code, message.to_string())) }]
    }

    /// A `call` (spec 8.2 steps 1-4, plan rulings 3 and 13): the id must be free, the function must exist, the scopes of
    /// the connection must allow it, and fewer than `max_calls_in_flight` calls may run; then the call service runs it,
    /// and its answer comes through `serve`. An answer carries data, so an API token needs `read` for any function, and
    /// `read` and `write` for a `write` function (fix H ruling R3); else the call gets `insufficient_scope` and does not
    /// run. `scope_refusal` checks `read` before this runs; this checks `write`. The scope checks come before a place is
    /// taken. The connection does not wait for the call: it stays free for
    /// other frames.
    fn call(&mut self, id: String, name: String, args: serde_json::Value) -> Vec<ServerMessage> {
        let Some(session) = self.session.as_ref() else {
            return vec![error("not_ready", "send hello first", Some(id))];
        };
        if self.call_ids.contains(&id) {
            return Connection::call_refusal(id, "id_in_use", "a call with this id has no answer yet");
        }
        let calls = self.hub.calls();
        let Some(scope) = calls.function(&name) else {
            return Connection::call_refusal(id, "unknown_function", "this server has no function with that name");
        };
        // `scope_refusal` refused a token with no `read` before the name was looked up; a `write` function also needs
        // `write`.
        if let Some(missing) = session.scopes.and_then(|scopes| scopes.lacks(false, scope == FunctionScope::Write)) {
            let message = format!("the API token of this connection has no scope {missing}");
            return Connection::call_refusal(id, "insufficient_scope", &message);
        }
        if self.call_ids.len() >= self.hub.limits.max_calls_in_flight {
            return Connection::call_refusal(id, "too_many_calls", "too many calls are running: wait for an answer");
        }
        let request_id = self.hub.request_id();
        Span::current().record("request_id", request_id.as_str());
        let request = CallRequest {
            name,
            args,
            call_id: id.clone(),
            request_id,
            user: session.user.clone(),
            scopes: session.scopes,
            mark: session.mark.clone(),
            binding: session.binding.clone(),
            client: self.client,
            commits: Arc::default(),
        };
        // A panic of the call future is caught here: the client gets `server_error` with a fixed message, and the `seq`
        // of what the call committed before.
        let commits = request.commits.clone();
        let running = std::panic::AssertUnwindSafe(calls.call(request)).catch_unwind();
        self.call_ids.insert(id.clone());
        // The task runs in the current span (the connection, in the `org` span of its org).
        ferrobase_spawn::spawn_in(&mut self.calls, async move {
            let answer = running.await.unwrap_or_else(|_| {
                tracing::error!(call = %shown(&id), "the future of a call panicked");
                CallAnswer::of(Err(ErrorBody::new("server_error", "the function failed".into())), commits.get())
            });
            (id, answer)
        });
        Vec::new()
    }

    /// The `callResult` of a call that ended: the answer of the call service, or `result_too_large` when the frame is over
    /// `max_frame_bytes` (the commit sequence stays in the error: the call wrote).
    fn call_result(&mut self, ended: Result<(String, CallAnswer), tokio::task::JoinError>) -> Vec<ServerMessage> {
        let (id, answer) = match ended {
            Ok(ended) => ended,
            Err(failure) => {
                // Only an abort ends a task with no answer, and only the drop of the set aborts: the call future's own
                // panic is caught in `call`. The id is not known here.
                tracing::error!(cancelled = failure.is_cancelled(), "a call task ended with no answer");
                return Vec::new();
            }
        };
        let (seq, session_ended) = (answer.seq, answer.session_ended);
        let frame = match answer.outcome {
            Ok(value) => ServerMessage::CallResult { id: id.clone(), ok: true, value: Some(value), seq, error: None },
            Err(mut body) => {
                body.seq = seq;
                ServerMessage::CallResult { id: id.clone(), ok: false, value: None, seq: None, error: Some(body) }
            }
        };
        let size = serde_json::to_string(&frame).map_or(usize::MAX, |text| text.len());
        let frame = if size <= self.hub.limits.max_frame_bytes {
            frame
        } else {
            let mut body = ErrorBody::new("result_too_large", "the answer of the function does not fit in a frame".into());
            body.seq = seq;
            record_failure("result_too_large", &body.message);
            ServerMessage::CallResult { id: id.clone(), ok: false, value: None, seq: None, error: Some(body) }
        };
        // The caller of the call is gone (a recheck before a write failed): the connection closes with 4003 after this
        // answer (spec 8.2 step 6), also when no revoke reached the hub, and whatever the answer is (the function can catch
        // the refusal, and its answer can be too large). The mark decides, not the code: a function can throw the code
        // `session_ended` itself. The answer does not wait for its commit frame: this connection closes, and the client
        // stops with its session.
        if session_ended {
            self.close_with = Some((CLOSE_SESSION_ENDED, "session_ended"));
        }
        let waits_for = seq.filter(|seq| !session_ended && self.session.as_ref().is_some_and(|session| *seq > session.last_commit));
        let out = match (waits_for, self.session.as_mut()) {
            (Some(seq), Some(session)) => {
                // The call stays in flight (its id and its place) until `release_held` queues the answer.
                session.held.entry(seq).or_default().push(frame);
                Vec::new()
            }
            _ => {
                self.call_ids.remove(&id);
                vec![frame]
            }
        };
        #[cfg(feature = "test-support")]
        self.hub.decided_calls.send_modify(|decided| *decided += 1);
        out
    }

    /// The answers of the calls whose commit frame is queued: each held entry with a key at most `last_commit`, in key
    /// order. Called only where the commit frame of `last_commit` is queued, after it, so that no answer goes before the
    /// commit frame of its `seq`, also when the commit was held back while the connection was busy. The id of each
    /// answer leaves `call_ids` here: until now the call counted as in flight.
    fn release_held(&mut self) -> Vec<ServerMessage> {
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let later = session.held.split_off(&session.last_commit.saturating_add(1));
        let due = std::mem::replace(&mut session.held, later);
        let frames: Vec<ServerMessage> = due.into_values().flatten().collect();
        for frame in &frames {
            if let ServerMessage::CallResult { id, .. } = frame {
                self.call_ids.remove(id);
            }
        }
        frames
    }

    /// The connection joins the hub before it reads the sequence number, so no commit can fall in
    /// between. `ready` carries that number S; every `commit` after it has a number above S, in
    /// rising order, because the commits with a number of S or lower are dropped.
    ///
    /// The protocol version is checked first, before the user: a client that this server cannot serve
    /// learns that, and the server reads nothing for it. Then the authenticator checks the token (1c spec section 9.3);
    /// the socket closes after its refusal.
    async fn hello(
        &mut self,
        protocol: u32,
        credential: HelloCredential,
        resume: Option<String>,
        fields: HelloFields,
    ) -> Vec<ServerMessage> {
        if self.ready() {
            return vec![error("invalid_message", "hello was sent already", None)];
        }
        if !(MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&protocol) {
            return self.refuse_protocol(format!("protocol {protocol}"));
        }
        let token = match credential {
            HelloCredential { token: Some(token), share: None } => token,
            HelloCredential { token: None, share: Some(share) } => return self.share_hello(protocol, share, fields).await,
            HelloCredential { .. } => {
                return vec![error("invalid_message", "a hello has exactly one of token and share", None)];
            }
        };
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![*message],
        };
        let Some(schema_version) = self.hub.schema_version() else {
            return vec![error("storage", "the server has no schema version", None)];
        };
        if !hello_field_ok(fields.build.as_deref()) || !hello_field_ok(fields.schema_version.as_deref()) {
            return vec![error(
                "invalid_message",
                format!("build and schemaVersion are at most {MAX_ID_BYTES} printable ASCII characters"),
                None,
            )];
        }
        if let Some(refusal) = self.generation_refusal(&fields) {
            return refusal;
        }
        // A revoke between the read of the session and the join of the index finds no connection: the count of revokes,
        // read before the session and again at the join, shows it (1c spec section 9.4).
        let revokes = self.hub.revokes();
        let (mut user, mut kind, mut mfa, mut scopes, binding, mut expires_at, mut mark, mut user_tag) =
            match self.identity_of(token.clone()).await {
                Ok(identity) => identity_parts(identity),
                Err(refusal) => return refusal,
            };
        let Some(user_slot) = self.hub.admit_user(&user.id) else {
            let max = self.hub.limits.max_connections_per_user;
            tracing::debug!(user.id = %user.id, max, code = "too_many_connections", "refused");
            self.close_with = Some((CLOSE_TRY_AGAIN, "too_many_connections"));
            return vec![error("too_many_connections", format!("a user holds at most {max} connections"), None)];
        };
        #[cfg(feature = "test-support")]
        wait_at_join(&self.hub).await;
        let (registration, commits, joined_at) = match self.hub.register(self.id, Some((&user.id, &binding)), &fields) {
            Ok(registered) => registered,
            // The hub closes all its sockets (`Hub::close_all`): this one gets no `ready`, and the same close.
            Err(stopped) => {
                drop(user_slot);
                self.close_with = Some(stopped);
                return Vec::new();
            }
        };
        // A `set_generation` between the first check and the join: `close_stale` may have run before this connection was
        // in the index and so missed it. The check after the join sees the new generation. The registration and the
        // user's place go with this return.
        if let Some(refusal) = self.generation_refusal(&fields) {
            return refusal;
        }
        // `ready` and the session fingerprint name the generation of this check, not the one of the first read.
        let schema_version = self.hub.schema_version().unwrap_or(schema_version);
        // A revoke came between: read the session again. A revoke after the join finds the connection in the index.
        if joined_at != revokes {
            match self.identity_of(token).await {
                Ok(identity) if identity.user.id == user.id && identity.binding == binding => {
                    (user, kind, mfa, scopes, _, expires_at, mark, user_tag) = identity_parts(identity);
                }
                Ok(_) => {
                    tracing::error!("the token of a hello names another session at its second read");
                    return vec![error("storage", "the session changed during the hello: connect again", None)];
                }
                // The registration and the user's place go with this return, before the error frame is sent.
                Err(refusal) => return refusal,
            }
        }
        if let (Some(at), Some(timer)) = (expires_at, self.hub.timer.get()) {
            // The wait starts now: the time is fixed, whatever the connection does.
            self.expiry = Some(timer.sleep_until(at));
        }
        // The time is read after the sequence number: a write key that the client got before this `ready` has a
        // time at or before it.
        let read = blocking(move || {
            let seq = database.seq()?;
            Ok::<_, QueryError>((seq, database.now_ms(), database.database_id()?))
        })
        .await;
        let (seq, time, database_id) = match read {
            Ok(Ok(read)) => read,
            Ok(Err(failure)) => return vec![HelloRead::of(&failure).frame("the sequence number")],
            Err(failure) => return vec![HelloRead::Failed(failure.to_string()).frame("the sequence number")],
        };
        Span::current().record("user.id", user.id.as_str());
        let session = session_fingerprint(database_id, &schema_version, &user, kind, mfa);
        let resumed = resume.as_deref() == Some(session.as_str());
        tracing::debug!(seq, resumed, kind = kind.as_str(), mfa, "ready");
        let ready_user = ReadyUser { id: user.id.clone(), role: user.role.clone() };
        let auth = ReadyAuth {
            kind: kind.as_str(),
            mfa,
            scopes: scopes.map(Scopes::names),
            package: user.session.package.clone(),
            reason: user.session.reason.clone(),
        };
        self.session = Some(Session {
            user,
            kind,
            binding,
            scopes,
            mark,
            last_commit: seq,
            ready_seq: seq,
            resumed,
            subscriptions: BTreeMap::new(),
            aggregates: BTreeMap::new(),
            watches: BTreeMap::new(),
            next_generation: 1,
            rows: 0,
            key_values: 0,
            held: BTreeMap::new(),
            _registration: registration,
        });
        self.places.user = Some(user_slot);
        self.new_commits = Some(commits);
        // `ready` names the version of the `hello`: the connection is answered in it.
        vec![ServerMessage::Ready {
            protocol,
            seq,
            schema_version,
            session,
            resumed,
            time,
            user: Some(ready_user),
            user_tag,
            auth,
            limits: self.hub.wire_limits(),
        }]
    }

    /// The `hello` of a share connection (spec 2d section 14.5; plan 2d-3 Task 13): the verifier checks the token
    /// (`invalid_token` and `token_expired` close with 4002, as an access token does), the connection takes a place of the
    /// limit of its share row (`share:<share row id>`), joins the index with no user, and gets `ready` with `user` null and
    /// `auth.kind` `share`. Its expiry closes the socket with 4002, on the clock of the rooms.
    async fn share_hello(&mut self, protocol: u32, share: String, fields: HelloFields) -> Vec<ServerMessage> {
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![*message],
        };
        let Some(schema_version) = self.hub.schema_version() else {
            return vec![error("storage", "the server has no schema version", None)];
        };
        if !hello_field_ok(fields.build.as_deref()) || !hello_field_ok(fields.schema_version.as_deref()) {
            return vec![error(
                "invalid_message",
                format!("build and schemaVersion are at most {MAX_ID_BYTES} printable ASCII characters"),
                None,
            )];
        }
        if let Some(refusal) = self.generation_refusal(&fields) {
            return refusal;
        }
        let Some(verifier) = self.hub.share_verifier.get().cloned() else {
            tracing::warn!("a hello share token, and the hub has no share verifier");
            return self.refuse_auth(&AuthRefusal::InvalidToken, None);
        };
        // The token is never logged: only the code of a refusal.
        let claims = match blocking(move || verifier.verify(&share)).await {
            Ok(Ok(claims)) => claims,
            Ok(Err(refusal)) => return self.refuse_auth(&refusal, None),
            Err(failure) => return self.refuse_auth(&AuthRefusal::Storage(failure.to_string()), None),
        };
        // The hub checks the end on its own clock too: a verifier on another clock cannot open a credential past its end.
        let clock = self.hub.rooms().clock();
        if clock.now_ms() >= claims.expires_at {
            return self.refuse_auth(&AuthRefusal::TokenExpired, None);
        }
        let key = claims.count_key();
        let Some(share_slot) = self.hub.admit_share(&key) else {
            let max = self.hub.limits.max_connections_per_user;
            tracing::debug!(max, code = "too_many_connections", "refused a share connection");
            self.close_with = Some((CLOSE_TRY_AGAIN, "too_many_connections"));
            return vec![error("too_many_connections", format!("a share link holds at most {max} connections"), None)];
        };
        let (registration, commits, _) = match self.hub.register(self.id, None, &fields) {
            Ok(registered) => registered,
            Err(stopped) => {
                drop(share_slot);
                self.close_with = Some(stopped);
                return Vec::new();
            }
        };
        if let Some(refusal) = self.generation_refusal(&fields) {
            return refusal;
        }
        let schema_version = self.hub.schema_version().unwrap_or(schema_version);
        let read = blocking(move || {
            let seq = database.seq()?;
            Ok::<_, QueryError>((seq, database.now_ms(), database.database_id()?))
        })
        .await;
        let (seq, time, database_id) = match read {
            Ok(Ok(read)) => read,
            Ok(Err(failure)) => return vec![HelloRead::of(&failure).frame("the sequence number")],
            Err(failure) => return vec![HelloRead::Failed(failure.to_string()).frame("the sequence number")],
        };
        let session = share_fingerprint(database_id, &schema_version, &claims);
        tracing::debug!(seq, kind = "share", "ready");
        self.expiry = Some(clock.sleep_until(claims.expires_at));
        // A share connection has no user and no session: its registration lives with the share state.
        let collection = self.hub.rooms().hold_share_collection(&claims.share.0);
        self.share = Some(ShareSession { claims: Arc::new(claims), _registration: registration, _collection: collection });
        self.places.share = Some(share_slot);
        self.new_commits = Some(commits);
        vec![ServerMessage::Ready {
            protocol,
            seq,
            schema_version,
            session,
            resumed: false,
            time,
            user: None,
            user_tag: None,
            auth: ReadyAuth { kind: "share", mfa: false, scopes: None, package: None, reason: None },
            limits: self.hub.wire_limits(),
        }]
    }

    /// The identity of a `hello` token, from the authenticator on a blocking thread (it can read the database). A
    /// refusal is the `error` frame of spec 9.3, and the close after it: 4002 for `invalid_token` and `token_expired`
    /// (the client gets a new token), 4003 for `session_ended` and `user_disabled` (the client stops). A `storage`
    /// failure keeps the socket open.
    async fn identity_of(&mut self, token: String) -> Result<Identity, Vec<ServerMessage>> {
        let Some(authenticator) = self.hub.authenticator.get().cloned() else {
            tracing::error!("a hello token, and the hub has no authenticator");
            return Err(vec![error("storage", "the server cannot check tokens", None)]);
        };
        let refusal = match blocking(move || authenticator.authenticate(&token)).await {
            Ok(Ok(identity)) => return Ok(identity),
            Ok(Err(refusal)) => refusal,
            Err(failure) => AuthRefusal::Storage(failure.to_string()),
        };
        Err(self.refuse_auth(&refusal, None))
    }

    /// The `error` frame of an auth refusal (with `id` for a `token` frame), and its close code (spec 9.3).
    fn refuse_auth(&mut self, refusal: &AuthRefusal, id: Option<String>) -> Vec<ServerMessage> {
        let code = refusal.code();
        let message = match refusal {
            AuthRefusal::InvalidToken => "the token does not verify, or names no user: get a new token".to_string(),
            AuthRefusal::TokenExpired => "the access token expired: get a new token".to_string(),
            AuthRefusal::SessionEnded => "the session ended: sign in again".to_string(),
            AuthRefusal::UserDisabled => "the user is disabled".to_string(),
            // The detail of a failed read goes to the log only (review M2 of 3a): the client gets a fixed message.
            AuthRefusal::Storage(message) => {
                tracing::error!(error = %message, "the token cannot be checked");
                return vec![error("storage", HELLO_STORAGE_MESSAGE, id)];
            }
            AuthRefusal::Busy => {
                tracing::warn!("a stop round stopped the read of a token; the client gets server_busy");
                return vec![error("server_busy", HELLO_BUSY_MESSAGE, id)];
            }
        };
        tracing::debug!(code, "refused");
        record_failure(code, &message);
        self.close_with = match refusal {
            AuthRefusal::InvalidToken | AuthRefusal::TokenExpired => Some((CLOSE_AUTH, code)),
            AuthRefusal::SessionEnded | AuthRefusal::UserDisabled => Some((CLOSE_SESSION_ENDED, code)),
            AuthRefusal::Storage(_) | AuthRefusal::Busy => None,
        };
        vec![error(code, message, id)]
    }

    /// The refusal of a frame of an impersonation connection whose actor may no longer act (1c spec section 21): before
    /// each `sub`, `agg`, `keys`, `write`, `call`, `chsub` and `chpub` of such a connection the authenticator checks the session and the actor's
    /// row now. A refusal is the `error` frame with the frame's id and the close of spec 9.3 (4003 for
    /// `session_ended`); the frame does not run. `None` for each other connection and frame.
    async fn actor_refusal(&mut self, message: &ClientMessage, keys_n: Option<u64>) -> Option<Vec<ServerMessage>> {
        let id = match message {
            ClientMessage::Sub { id, .. }
            | ClientMessage::Agg { id, .. }
            | ClientMessage::Write { id, .. }
            | ClientMessage::Call { id, .. }
            | ClientMessage::ChSub { id, .. }
            | ClientMessage::ChPub { id, .. }
            | ClientMessage::Watch { id, .. }
            | ClientMessage::Keys { sub: id, .. } => id.clone(),
            // A `chunsub` or an `unwatch`, as an `unsub`, only lowers the load: it is never refused.
            ClientMessage::Hello { .. }
            | ClientMessage::Token { .. }
            | ClientMessage::Ping {}
            | ClientMessage::Unsub { .. }
            | ClientMessage::ChUnsub { .. }
            | ClientMessage::Unwatch { .. } => {
                return None;
            }
        };
        let mut answer = self.actor_check(id.clone()).await?;
        let is_call = matches!(message, ClientMessage::Call { .. });
        for frame in &mut answer {
            match frame {
                // A refused `call` is a `callResult`, as each refusal after the checks of the frame (plan 2d-1 rulings).
                ServerMessage::Error { code, message, .. } if is_call => {
                    let body = ErrorBody::new(code, std::mem::take(message));
                    *frame = ServerMessage::CallResult { id: id.clone(), ok: false, value: None, seq: None, error: Some(body) };
                }
                ServerMessage::Error { n, .. } => *n = keys_n,
                _ => {}
            }
        }
        Some(answer)
    }

    /// The actor check of an impersonation connection (1c spec section 21; plan 2d-3 ruling 42), for a frame with the id
    /// `id` of any kind: the JSON frames of [`Connection::actor_refusal`], and each binary Yjs frame that reads or writes a
    /// document (a `state_request`; Task 10 adds `update`). The authenticator checks the session and the actor's row now.
    /// A refusal is the `error` frame with `id` and the close of spec 9.3 (4003 for `session_ended`); `None` when the
    /// connection is no impersonation connection, or when the actor may still act.
    pub(crate) async fn actor_check(&mut self, id: String) -> Option<Vec<ServerMessage>> {
        let mark = self.session.as_ref()?.mark.clone()?;
        let Some(authenticator) = self.hub.authenticator.get().cloned() else {
            return Some(vec![error("storage", "the server cannot check tokens", Some(id))]);
        };
        let refusal = match blocking(move || authenticator.check_actor(&mark)).await {
            Ok(Ok(())) => return None,
            Ok(Err(refusal)) => refusal,
            Err(failure) => AuthRefusal::Storage(failure.to_string()),
        };
        Some(self.refuse_auth(&refusal, Some(id)))
    }

    /// The refusal of each frame of a share connection other than `ping` and `token` (spec 2d section 14.5; ruling 16):
    /// `not_allowed` before the frame's own handling, with its id (a `writeResult` for a `write`, a `callResult` for a
    /// `call`). The connection stays open. `None` for a connection of a user.
    fn share_refusal(&self, message: &ClientMessage, keys_n: Option<u64>) -> Option<ServerMessage> {
        self.share.as_ref()?;
        let text = "a share connection opens one document and sends no other frame";
        // Refuse by default (ruling 16; spec risk 9): each frame but `ping` and `token`, also each frame kind that a later
        // part adds. `token` goes to its own handling, which only a signed-in session passes.
        let id = match message {
            ClientMessage::Ping {} | ClientMessage::Token { .. } => return None,
            ClientMessage::Write { id, .. } => {
                record_failure("not_allowed", text);
                let body = ErrorBody::new("not_allowed", text.to_string());
                return Some(ServerMessage::WriteResult { id: id.clone(), ok: false, seq: None, error: Some(body) });
            }
            ClientMessage::Call { id, .. } => {
                record_failure("not_allowed", text);
                let body = ErrorBody::new("not_allowed", text.to_string());
                return Some(ServerMessage::CallResult { id: id.clone(), ok: false, value: None, seq: None, error: Some(body) });
            }
            ClientMessage::Sub { id, .. }
            | ClientMessage::Agg { id, .. }
            | ClientMessage::Unsub { id }
            | ClientMessage::ChSub { id, .. }
            | ClientMessage::ChUnsub { id }
            | ClientMessage::ChPub { id, .. }
            | ClientMessage::Watch { id, .. }
            | ClientMessage::Unwatch { id }
            | ClientMessage::Keys { sub: id, .. } => Some(id.clone()),
            ClientMessage::Hello { .. } => None,
        };
        tracing::debug!(code = "not_allowed", "refused a frame of a share connection");
        record_failure("not_allowed", text);
        Some(ServerMessage::Error { code: "not_allowed".into(), message: text.into(), id, n: keys_n, supported: None, limit: None })
    }

    /// The refusal of a frame that the scopes of the connection's API token do not allow (1c spec section 9.2): a `sub`,
    /// an `agg`, a `keys`, a `chsub`, a `watch` or a `call` needs `read`, and a `write` or a `chpub` needs `write` (plan 2d-2 ruling K:
    /// a channel delivers data, and a publish changes what others see; `chunsub` is free; fix H: a call answers data). A
    /// `write` gets a `writeResult`, a `call` a `callResult` (before its name is looked up, so no function-name probe),
    /// another frame an `error` with its id. The connection stays open. A connection of a session has no scopes, and
    /// nothing is refused. The `write` that a `write` function needs is checked in `call`, after the function is known.
    fn scope_refusal(&self, message: &ClientMessage, keys_n: Option<u64>) -> Option<ServerMessage> {
        let scopes = self.session.as_ref()?.scopes?;
        let refused = |scope: &str| format!("the API token of this connection has no scope {scope}");
        let (id, message) = match message {
            // A call answers data, so it needs `read`; the check comes before the name is looked up, so that a token with
            // no `read` cannot learn which functions exist. `call` checks the `write` of a `write` function.
            ClientMessage::Call { id, .. } if !scopes.read => {
                let message = refused("read");
                record_failure("insufficient_scope", &message);
                let body = ErrorBody::new("insufficient_scope", message);
                return Some(ServerMessage::CallResult { id: id.clone(), ok: false, value: None, seq: None, error: Some(body) });
            }
            ClientMessage::Write { id, .. } if !scopes.write => {
                let message = refused("write");
                record_failure("insufficient_scope", &message);
                let body = ErrorBody::new("insufficient_scope", message);
                return Some(ServerMessage::WriteResult { id: id.clone(), ok: false, seq: None, error: Some(body) });
            }
            ClientMessage::Sub { id, .. }
            | ClientMessage::Agg { id, .. }
            | ClientMessage::Keys { sub: id, .. }
            | ClientMessage::ChSub { id, .. }
            | ClientMessage::Watch { id, .. }
                if !scopes.read =>
            {
                (id.clone(), refused("read"))
            }
            ClientMessage::ChPub { id, .. } if !scopes.write => (id.clone(), refused("write")),
            _ => return None,
        };
        tracing::debug!(code = "insufficient_scope", "refused");
        record_failure("insufficient_scope", &message);
        Some(ServerMessage::Error { code: "insufficient_scope".into(), message, id: Some(id), n: keys_n, supported: None, limit: None })
    }

    /// The `token` frame (1c spec section 9.2): a new access token of the connection's session from the
    /// authenticator. It does not rotate a refresh token. A connection of a `user` or a `package` session renews this way
    /// (a package session: ruling R2 of the package-sessions design). A connection of an API token or of an
    /// impersonation session gets `not_allowed`, and stays open. An ended session is `session_ended` and closes with
    /// 4003.
    async fn token(&mut self, id: String) -> Vec<ServerMessage> {
        let binding = match self.session.as_ref().map(|session| (session.kind, &session.binding)) {
            Some((SessionKind::User | SessionKind::Package, binding @ Binding::Session { .. })) => binding.clone(),
            _ => {
                let message = "this connection cannot get a new access token: only a signed-in session can";
                tracing::debug!(code = "not_allowed", "refused");
                record_failure("not_allowed", message);
                return vec![error("not_allowed", message, Some(id))];
            }
        };
        let Some(authenticator) = self.hub.authenticator.get().cloned() else {
            return vec![error("storage", "the server cannot make tokens", Some(id))];
        };
        let refusal = match blocking(move || authenticator.access_token(&binding)).await {
            Ok(Ok((token, expires_at))) => return vec![ServerMessage::Token { id, token, expires_at }],
            Ok(Err(refusal)) => refusal,
            Err(failure) => AuthRefusal::Storage(failure.to_string()),
        };
        self.refuse_auth(&refusal, Some(id))
    }

    /// The refusal of a `hello` whose schema version or build is not the current generation: the error frame, then the
    /// close [`CLOSE_GENERATION_CHANGED`], in the order of `refuse_protocol`. `None` when the `hello` is current.
    fn generation_refusal(&mut self, fields: &HelloFields) -> Option<Vec<ServerMessage>> {
        if !self.hub.is_stale(fields) {
            return None;
        }
        tracing::debug!(code = "generation_changed", "refused");
        self.close_with = Some((CLOSE_GENERATION_CHANGED, GENERATION_CHANGED.reason));
        Some(vec![error("generation_changed", "the client is not the current build of this server; load the current build", None)])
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
            n: None,
            supported: Some(Supported { min: MIN_PROTOCOL_VERSION, max: PROTOCOL_VERSION }),
            limit: None,
        }]
    }

    /// Validates a `sub` and answers it with a `snapshot`, or with a `delta` from `since` (spec section 8).
    ///
    /// A delta is tried only when the connection is resumed or `since` is at or above the `seq` of its
    /// `ready` (`Session::resume_from`), the collection is not dependent, and the
    /// window's end is known from the `sub` (an `until`, or an open window); `Database::query_delta`
    /// refuses the rest (`since` below the horizon or above the current number, too many entries). Each
    /// other case takes the snapshot path, as a `sub` with no `since`. So a dependent subscription always
    /// builds its `sent` map from a snapshot.
    ///
    /// A `sub` with `expand` takes a delta on the same terms. Its plan is made from the schema before the
    /// query (a refused path is `invalid_expand`, also when `Limits::prefetch` is off); with the prefetch on,
    /// its query reads the rows and every node for the session's user in one read transaction
    /// (`Database::query_expanded`, `Database::query_delta_expanded`), and the frame has `expanded`.
    ///
    /// A `sub` with `keys` (protocol 4) has no `where` and no order (`invalid_message`); it can have `expand`.
    /// Its key field and its values are checked before the query (`invalid_keys`), and its answer is the rows
    /// of the values (`Database::query_keys`), or their delta (`Database::query_keys_delta`), with the nodes
    /// of the plan for a `sub` with `expand`.
    ///
    /// A `sub` with `search` (protocol 6, 1d spec section 8) is checked after its collection is found and before its
    /// filter is read (`checked_search`). Its `since` is ignored: the answer is the snapshot of `Database::search`, and
    /// the feed follows it by query (`Tracking::Queried`), as a dependent collection.
    fn subscribe(&mut self, request: SubRequest, order: Order, span: Span) -> Vec<ServerMessage> {
        let SubRequest { id, address, filter, keys, since, expand, search } = request;
        let shape = match (&filter, &keys) {
            (Some(_), Some(_)) => Some("a sub has where or keys, not both"),
            (None, None) => Some("a sub needs where or keys"),
            (None, Some(_)) if order.terms.is_some() || order.limit.is_some() || order.until.is_some() => {
                Some("a sub with keys has no orderBy, limit or until")
            }
            _ => None,
        };
        if let Some(message) = shape {
            return refuse("invalid_message", message.to_string(), &id, None);
        }
        let filter = filter.flatten();
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![*message],
        };
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let limits = SetLimits {
            values: self.hub.limits.key_values,
            bytes: self.hub.limits.key_set_bytes,
            connection: self.hub.limits.connection_key_values,
            others: session.key_values,
        };
        // A `chsub` id shares the space of the ids of `sub` and `agg` (spec 7.3).
        if let Some(holder) = session.holder(&id).or_else(|| channel_holder(&self.channel_subs, &self.pending_channels, &id)) {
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
        // One schema for the whole request: an operation can replace the schema of the database meanwhile.
        let schema = database.schema();
        let Some(definition) = schema.collections.get(&collection) else {
            return unknown(format!("unknown collection \"{collection}\""));
        };
        let search = match search {
            None => None,
            Some(spec) => {
                let request = SearchRequest { keys: keys.is_some(), expand: expand.is_some(), order: &order };
                match checked_search(request, session, self.hub.limits.search_subscriptions, definition, &collection, &spec) {
                    Ok(search) => Some(search),
                    Err((code, message)) => {
                        record_failure(code, &message);
                        return vec![error(code, message, Some(id))];
                    }
                }
            }
        };
        if let Some(search) = &search {
            span.record("search.terms", search.terms());
            span.record("search.snippets", search.snippets());
        }
        let keys = match keys.map(|spec| key_request(&database, &collection, &spec, limits)).transpose() {
            Ok(keys) => keys,
            Err(Refused { message, limit }) => return refuse("invalid_keys", message, &id, limit),
        };
        let filter = match filter.as_ref().map(read_condition).transpose() {
            Ok(filter) => filter,
            Err(failure) => {
                let message = format!("invalid filter: {failure}");
                record_failure("invalid_expression", &message);
                return vec![error("invalid_expression", message, Some(id))];
            }
        };
        if let Some(message) = audit_collection_refusal(definition, filter.as_ref()) {
            record_failure(AUDIT_COLLECTION_REQUIRED, message);
            return vec![error(AUDIT_COLLECTION_REQUIRED, message, Some(id))];
        }
        let ordered = match order.extent() {
            Ok(ordered) => ordered,
            Err(message) => {
                record_failure("invalid_order", message);
                return vec![error("invalid_order", message, Some(id))];
            }
        };
        // The plan depends on the schema and the paths alone, never on a user or a row.
        let plan = match expand.map(|paths| schema.expand_plan(&collection, &paths)).transpose() {
            Ok(plan) => plan,
            Err(failure) => {
                let failure = QueryError::InvalidExpand(failure);
                let message = failure.to_string();
                record_failure(failure.code(), &message);
                return vec![error(failure.code(), message, Some(id))];
            }
        };
        // With the prefetch off, the paths are checked and the plan is not kept: no frame has `expanded`.
        let plan = plan.filter(|_| self.hub.limits.prefetch);
        if let Some(plan) = &plan {
            span.record("nodes", plan.nodes().len());
        }
        let dependent = schema.is_dependent(&collection);
        let definition = definition.clone();
        let user = session.user.clone();
        // `since` is a claim of the client: it is used only on a resumed connection or when it is at or above
        // the `seq` of `ready`, and the delta is computed for this session's user and the rules of now. A search
        // never takes a delta: its feed needs the ids that a snapshot sent (1d spec 10.3).
        let resume_from = session.resume_from(since).filter(|_| !dependent && search.is_none());
        if search.is_some() && since.is_some() {
            span.record("no_delta", ResumeRefusal::Search.reason());
        }
        let query = SubQuery {
            collection: collection.clone(),
            filter: filter.clone(),
            ordered,
            since,
            resume_from,
            dependent,
            plan: plan.clone().map(|plan| (plan, self.hub.limits.expand_limits())),
            keys: keys.clone(),
            search: search.clone(),
            search_ops: self.hub.limits.search_ops,
        };
        // The query takes a permit first (`SUB_QUERY_PERMITS`); the task loop waits for the permit and the
        // query and keeps reading the socket and the commits meanwhile.
        let work = permitted_query(&self.hub.counters, &self.hub.sub_permits, SUB_COUNTS, span.clone(), move || {
            answer_sub(&database, &user, query)
        });
        self.pending =
            Some(PendingQuery::Sub(Box::new(PendingSub { id, collection, filter, definition, dependent, plan, keys, search, span, work })));
        Vec::new()
    }

    /// Changes the set of a key subscription (spec section 9.4). An `add` with `since` gets a delta only when
    /// `since` is also at or below the last commit that the connection has handled (spec section 12). The
    /// frame is checked whole first: a refusal (`invalid_message`, `invalid_keys`) changes nothing. Then
    /// `remove` leaves the set at once, with no answer, and frees the rows of its values. The rest can be
    /// refused (`too_many_rows` for a connection at its row limit after the remove, then the errors of the
    /// query): the remove stays, and no value joins. Each error carries the subscription's id and the `n`. An
    /// `add` with no new value is answered at once with an empty `keyed`; one with new values reads their rows
    /// as the one pending query of the connection (a permit of `SUB_QUERY_PERMITS`, as a `sub`), and
    /// `finish_keys` answers.
    fn keys(&mut self, request: KeysRequest, span: Span) -> Vec<ServerMessage> {
        let KeysRequest { sub, n, add, remove, since } = request;
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => {
                let mut failure = *message;
                if let ServerMessage::Error { n: frame_n, .. } = &mut failure {
                    *frame_n = Some(n);
                }
                return vec![failure];
            }
        };
        let expand = self.hub.limits.expand_limits();
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let (last_commit, user, key_values) = (session.last_commit, session.user.clone(), session.key_values);
        let resume_from = session.resume_from(since);
        let Some(subscription) = session.subscriptions.get_mut(&sub) else {
            return refuse_keys("invalid_message", format!("no key subscription \"{sub}\""), sub, n, None);
        };
        let Some(set) = subscription.keys.as_mut() else {
            return refuse_keys("invalid_message", format!("no key subscription \"{sub}\""), sub, n, None);
        };
        if let Some(last) = set.last_n()
            && n <= last
        {
            return refuse_keys("invalid_message", format!("n must be larger than {last}"), sub, n, None);
        }
        if add.is_none() && remove.is_none() {
            return refuse_keys("invalid_message", "keys needs add or remove".to_string(), sub, n, None);
        }
        if since.is_some() && add.is_none() {
            return refuse_keys("invalid_message", "since needs add".to_string(), sub, n, None);
        }
        let limits = SetLimits {
            values: self.hub.limits.key_values,
            bytes: self.hub.limits.key_set_bytes,
            connection: self.hub.limits.connection_key_values,
            others: key_values - set.len(),
        };
        // The lists are bounded before any other work on them.
        if let Err(Refused { message, limit }) =
            check_lists(add.as_deref().unwrap_or_default(), remove.as_deref().unwrap_or_default(), limits)
        {
            return refuse_keys("invalid_keys", message, sub, n, limit);
        }
        let field = set.key().field().to_string();
        let checked = parse_values(&field, remove.as_deref().unwrap_or_default()).and_then(|remove| {
            let added = parse_values(&field, add.as_deref().unwrap_or_default())?;
            let fresh = set.plan(&remove, &added, limits)?;
            Ok((remove, fresh))
        });
        let (remove, fresh) = match checked {
            Ok(checked) => checked,
            Err(Refused { message, limit }) => return refuse_keys("invalid_keys", message, sub, n, limit),
        };
        // The frame is valid: its remove applies now, whatever comes after.
        let before = set.len();
        let freed = set.take(n, &remove);
        subscription.rows = subscription.rows.saturating_sub(freed);
        session.rows = session.rows.saturating_sub(freed);
        session.key_values -= before - set.len();
        debug_assert_eq!(set.rows(), subscription.rows, "the row counts of the set after a remove");
        if let Tracking::Queried { sent, held } = &mut subscription.tracking {
            // The client drops the rows of the removed values itself. One pass over `held`, with one
            // lookup in a hash set for each entry: linear.
            let removing: HashSet<&str> = remove.iter().map(RowId::as_str).collect();
            held.retain(|row, value| {
                let removed = removing.contains(value.as_str());
                if removed {
                    sent.remove(row);
                }
                !removed
            });
        }
        span.record("new", fresh.len());
        if add.is_none() {
            return Vec::new();
        }
        if fresh.is_empty() {
            span.record("seq", last_commit);
            return vec![ServerMessage::Keyed {
                sub,
                n,
                seq: last_commit,
                values: Vec::new(),
                rows: Vec::new(),
                deletes: None,
                full: true,
                // No rows: nothing to expand.
                expanded: None,
            }];
        }
        // A connection at its row limit (after the remove) is refused before any query runs.
        if session.rows >= MAX_CONNECTION_ROWS {
            return refuse_keys("too_many_rows", connection_rows_message(), sub, n, Some(Limit::Connection));
        }
        // A `since` above the last handled commit gets the full answer: a commit that is still to be handled
        // can have moved a row into a new value at or below `since`, and a delta from `since` does not hold
        // that row; the commit would then judge the row against a set without the value and delete it.
        let dependent = database.schema().is_dependent(&subscription.collection);
        let ahead = resume_from.is_some_and(|since| since > last_commit);
        let no_delta = match (dependent, ahead) {
            (true, _) => "dependent",
            (false, true) => "ahead",
            (false, false) => "not_resumed",
        };
        let resume_from = resume_from.filter(|_| !dependent && !ahead);
        let plan = subscription.plan.clone().map(|plan| (plan, expand));
        let query = KeysQuery { key: set.key().clone(), values: fresh.clone(), since, resume_from, no_delta, plan };
        let work = permitted_query(&self.hub.counters, &self.hub.sub_permits, SUB_COUNTS, span.clone(), move || {
            answer_keys(&database, &user, query)
        });
        self.pending = Some(PendingQuery::Keys(Box::new(PendingKeys { sub, n, values: fresh, span, work })));
        Vec::new()
    }

    /// Answers the pending `keys` with the result of its query: the `keyed` frame, or the error with the
    /// frame's `n`. The new values join the set with the answer's `seq` and its rows (`KeySet::join`). On an
    /// error they join nothing, and the subscription stays live with its set (the frame's remove stays
    /// applied): also on `too_many_rows`, when the rows would take the connection past
    /// `MAX_CONNECTION_ROWS`, or a subscription of a dependent collection past `Limits::snapshot_rows`. The
    /// rows of `expanded` do not count.
    fn finish_keys(&mut self, pending: PendingKeys, result: KeysResult) -> Vec<ServerMessage> {
        let PendingKeys { sub, n, values, span, .. } = pending;
        let database = self.hub.database.get().cloned();
        let _entered = span.enter();
        let Some(answer) = result else {
            return vec![keys_error("storage", "the permits of the sub queries are closed", sub, n)];
        };
        let answer = match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(failure)) => return refuse_keys(failure.code(), failure.to_string(), sub, n, query_limit(&failure, Limit::Answer)),
            Err(failure) => return refuse_keys("storage", failure.to_string(), sub, n, None),
        };
        let (rows, deletes, seq, full, nodes) = match answer {
            KeysAnswer::Full { rows, seq, nodes } => (rows, None, seq, true, nodes),
            KeysAnswer::Delta { delta, .. } => (delta.rows, Some(delta.deletes), delta.seq, false, delta.nodes),
        };
        let span = Span::current();
        span.record("answer", if full { "full" } else { "delta" });
        span.record("rows", rows.len());
        span.record("seq", seq);
        if let Some(deletes) = &deletes {
            span.record("deletes", deletes.len());
        }
        let (Some(session), Some(database)) = (self.session.as_mut(), database) else { return Vec::new() };
        if session.rows.saturating_add(rows.len()) > MAX_CONNECTION_ROWS {
            return refuse_keys("too_many_rows", connection_rows_message(), sub, n, Some(Limit::Connection));
        }
        let last_commit = session.last_commit;
        // While the query ran, the connection handled no frame and no commit: the subscription is there.
        let Some(subscription) = session.subscriptions.get_mut(&sub) else { return Vec::new() };
        let Some(set) = subscription.keys.as_mut() else { return Vec::new() };
        if let (Tracking::Queried { sent, held }, Some(definition)) =
            (&mut subscription.tracking, database.schema().collections.get(&subscription.collection))
        {
            // A row of the answer can be in `sent` already: it moved from a value of the set into a new one.
            let held_after = sent.len() + rows.iter().filter(|row| !sent.contains_key(&id_of(row))).count();
            if held_after > self.hub.limits.snapshot_rows {
                let failure = QueryError::TooManyRows { limit: self.hub.limits.snapshot_rows };
                return refuse_keys(failure.code(), failure.to_string(), sub, n, Some(Limit::Subscription));
            }
            for row in &rows {
                sent.insert(id_of(row), fingerprint(definition, row));
                if let Some(value) = set.value_of(row) {
                    held.insert(id_of(row), value.to_string());
                }
            }
        }
        let before = set.len();
        set.join(&values, seq, &rows);
        // No commit at or below `seq` comes after the commits that the connection has handled.
        set.settle(last_commit);
        subscription.rows += rows.len();
        session.rows += rows.len();
        // The frame was checked against the count of the connection, and no frame was handled since.
        session.key_values += set.len() - before;
        let expanded = subscription.plan.as_ref().map(|plan| expanded(plan, nodes));
        debug_assert!(session.rows_hold(), "the row counts after a keyed");
        debug_assert!(session.key_values_hold(), "the key value count after a keyed");
        vec![ServerMessage::Keyed { sub, n, seq, values, rows, deletes, full, expanded }]
    }

    /// Validates an `agg` and starts its query: the `aggSnapshot` comes from `finish_agg`. The query is a
    /// read like that of a `sub`: it takes a message token (the caller did), waits for a permit of
    /// `SUB_QUERY_PERMITS` and runs on a blocking thread, as the one pending query of the connection
    /// (`PendingQuery`). It runs for the session's user, whatever the message says.
    ///
    /// A refusal answers at once and keeps nothing. The request is checked in the data layer: the checks
    /// that need no read (the fields, the kinds, the names) run here; the filter is checked with the query.
    fn aggregate(&mut self, id: String, address: String, filter: Option<Json>, query: AggregateQuery, span: Span) -> Vec<ServerMessage> {
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![*message],
        };
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        // A `chsub` id shares the space of the ids of `sub` and `agg` (spec 7.3).
        if let Some(holder) = session.holder(&id).or_else(|| channel_holder(&self.channel_subs, &self.pending_channels, &id)) {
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
        let schema = database.schema();
        let Some(definition) = schema.collections.get(&collection) else {
            return unknown(format!("unknown collection \"{collection}\""));
        };
        let filter = match filter.as_ref().map(read_condition).transpose() {
            Ok(filter) => filter,
            Err(failure) => {
                let message = format!("invalid filter: {failure}");
                record_failure("invalid_expression", &message);
                return vec![error("invalid_expression", message, Some(id))];
            }
        };
        if let Some(message) = audit_collection_refusal(definition, filter.as_ref()) {
            record_failure(AUDIT_COLLECTION_REQUIRED, message);
            return vec![error(AUDIT_COLLECTION_REQUIRED, message, Some(id))];
        }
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
                return vec![with_limit(error(code, message, Some(id)), query_limit(&failure, Limit::Answer))];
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
        let generation = session.next_generation;
        session.next_generation += 1;
        let live = LiveAggregate::new(collection, filter, query, &groups, seq, generation, self.hub.counters.clone());
        session.aggregates.insert(id.clone(), live);
        vec![ServerMessage::AggSnapshot { agg: id, seq, groups }]
    }

    /// Answers the pending `sub` with the result of its query: the `snapshot` or `delta` frame, or the error.
    fn finish_sub(&mut self, pending: PendingSub, result: SubResult) -> Vec<ServerMessage> {
        let PendingSub { id, collection, filter, definition, dependent, plan, keys, search, span, .. } = pending;
        let _entered = span.enter();
        let Some(answer) = result else {
            return vec![error("storage", "the permits of the sub queries are closed", Some(id))];
        };
        let answer = match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(failure)) => {
                let (code, message) = (failure.code(), failure.to_string());
                record_failure(code, &message);
                return vec![with_limit(error(code, message, Some(id)), query_limit(&failure, Limit::Answer))];
            }
            Err(failure) => {
                record_failure("storage", &failure.to_string());
                return vec![error("storage", failure.to_string(), Some(id))];
            }
        };
        let (rows, seq, window) = match &answer {
            Answer::Snapshot { rows, seq, window, .. } => (rows, *seq, window),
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
        // A dependent collection and a search never take a delta: `sent` holds exactly the rows of the snapshot.
        let queried = dependent || search.is_some();
        if queried && rows.len() > self.hub.limits.snapshot_rows {
            let failure = QueryError::TooManyRows { limit: self.hub.limits.snapshot_rows };
            return refuse(failure.code(), failure.to_string(), &id, Some(Limit::Subscription));
        }
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        // The server does not know which rows the client holds: a delta counts its rows, as a snapshot does.
        // The rows of `expanded` do not count: the server keeps nothing of them.
        let count = rows.len();
        if session.rows.saturating_add(count) > MAX_CONNECTION_ROWS {
            return too_many_connection_rows(id);
        }
        // The query projected the rows for the user, and refused a filter or an order on a field that the
        // user can read in no row.
        // The values of a key subscription are live after the answer's number.
        let keys = keys.map(|(key, values)| KeySet::new(key, &values, seq, rows));
        let tracking = if queried {
            // A rule with exists, and a match, are never evaluated in memory: the feed queries the rows again. A
            // dependent collection never takes a delta (`resume_from` is none for it, and `query_delta`
            // refuses it), nor does a search (`resume_from` is none for it), so `sent` always holds exactly the rows
            // of a snapshot. `fingerprint` covers `_snippets`: it is a key of the row.
            let held = keys.as_ref().map_or_else(BTreeMap::new, |set| {
                rows.iter().filter_map(|row| set.value_of(row).map(|value| (id_of(row), value.to_string()))).collect()
            });
            Tracking::Queried { sent: rows.iter().map(|row| (id_of(row), fingerprint(&definition, row))).collect(), held }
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
        session.key_values += keys.as_ref().map_or(0, KeySet::len);
        // The `expanded` list has one entry for each node that the read did not leave out, in plan order. A
        // `sub` with no plan gets no `expanded`.
        let (frame, window) = match answer {
            Answer::Snapshot { rows, seq, window, nodes } => {
                let until = match &window {
                    Some(Window { end: WindowEnd::Until(value), .. }) => Some(UntilValue { value: value.clone() }),
                    _ => None,
                };
                let expanded = plan.as_ref().map(|plan| expanded(plan, nodes));
                span.record("node_rows", node_rows(expanded.as_deref()));
                // The user's own terms only (1d spec 8.2, decision 30): the member leaks nothing.
                let ignored = search.as_ref().map_or_default(|search| search.ignored().to_vec());
                (ServerMessage::Snapshot { sub: id.clone(), rows, seq, until, expanded, ignored }, window)
            }
            Answer::Delta { since, delta, window } => {
                let Delta { rows, deletes, seq, nodes } = delta;
                let expanded = plan.as_ref().map(|plan| expanded(plan, nodes));
                span.record("node_rows", node_rows(expanded.as_deref()));
                (ServerMessage::Delta { sub: id.clone(), since, seq, rows, deletes, expanded }, window)
            }
        };
        // After a delta as after a snapshot, the feed continues from its number: commits at or below it are skipped.
        let subscription = Subscription { collection, filter, window, rows: count, tracking, synced_seq: seq, plan, keys, search };
        session.subscriptions.insert(id, subscription);
        debug_assert!(session.rows_hold(), "the row counts after an answer");
        debug_assert!(session.key_values_hold(), "the key value count after an answer");
        vec![frame]
    }

    /// True while the connection waits for its pending query (of a `sub`, an `agg` or a `keys`), has a commit
    /// that waits for a feed permit (`commit_wait`), or has queued work: then a commit and a client frame
    /// (other than `ping`) wait in the queues, so that they are handled in arrival order after the answer or
    /// the waiting commit.
    fn busy(&self) -> bool {
        self.pending.is_some() || self.commit_wait.is_some() || !self.queued.is_empty() || !self.queued_frames.is_empty()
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

    /// The first queued commit, when no query (of a `sub`, an `agg` or a `keys`) is pending and no commit
    /// waits for a feed permit.
    fn next_queued_commit(&mut self) -> Option<Arc<Commit>> {
        if self.pending.is_some() || self.commit_wait.is_some() {
            return None;
        }
        let commit = self.queued.pop_front()?;
        self.hub.counters.queued_commits.fetch_sub(1, Ordering::Relaxed);
        Some(commit)
    }

    /// The first queued client frame, when no query (of a `sub`, an `agg` or a `keys`) is pending, no commit
    /// waits for a feed permit and no commit is queued.
    fn next_queued_frame(&mut self) -> Option<QueuedFrame> {
        if self.pending.is_some() || self.commit_wait.is_some() || !self.queued.is_empty() {
            return None;
        }
        self.queued_frames.pop_front()
    }

    /// A text frame that came while the connection was busy: a `ping` after `hello` is answered at once
    /// (it is never refused, and the client counts the socket dead without an answer); every other frame
    /// waits in `queued_frames`, in order.
    fn on_busy_text(&mut self, text: &str) -> Vec<ServerMessage> {
        if self.session.is_some() && matches!(ferrobase_json::from_str::<ClientMessage>(text), Ok(ClientMessage::Ping {})) {
            return vec![ServerMessage::Pong];
        }
        self.queued_frames.push_back(QueuedFrame::Text(text.to_string()));
        Vec::new()
    }

    /// Drops all that the connection holds but its socket, when the connection ends: the queues, the pending
    /// query and the waiting commit (and the permits they wait for), the re-run, the calls in flight, the session (its
    /// subscriptions and its registration in the hub), the channel of commits, its Yjs rooms and transfers, and its
    /// places in the limits. A second call finds nothing left.
    fn release(&mut self) {
        self.clear_queues();
        self.yjs_release();
        self.rerun = None;
        // The channel subscriptions leave the hub's table now; the queue's `Weak` links cover a way out with no release.
        self.channel_subs.clear();
        self.pending_channels.clear();
        self.channel_rules.abort_all();
        // A call that started before a revoke must not run on after the connection ended. The drop of the connection
        // aborts them too (its `JoinSet`); this is earlier, before the close frame and its handshake.
        self.calls.abort_all();
        self.call_ids.clear();
        self.session = None;
        self.signal_due = None;
        self.new_commits = None;
        self.commits = None;
        self.places.give_back();
    }

    /// Drops what the queues hold, when the connection ends.
    fn clear_queues(&mut self) {
        let dropped = std::mem::take(&mut self.queued).len();
        self.hub.counters.queued_commits.fetch_sub(dropped, Ordering::Relaxed);
        self.queued_frames.clear();
        self.pending = None;
        self.commit_wait = None;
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
                    error: Some(ErrorBody::new("invalid_message", message)),
                }];
            }
        };
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![*message],
        };
        let Some(session) = self.session.as_ref() else { return Vec::new() };
        let (user, mark) = (session.user.clone(), session.mark.clone());
        let ops = match ops.into_iter().map(Op::try_from).collect::<Result<Vec<Op>, _>>() {
            Ok(ops) => ops,
            Err(failure) => {
                let message = failure.to_string();
                record_failure("unknown_collection", &message);
                return vec![ServerMessage::WriteResult {
                    id,
                    ok: false,
                    seq: None,
                    error: Some(ErrorBody::new("unknown_collection", message)),
                }];
            }
        };
        let request_id = self.hub.request_id();
        Span::current().record("request_id", request_id.as_str());
        let code = self.hub.server_code();
        let logged_id = request_id.clone();
        // A write of an impersonation session writes its mark in the commit's transaction (1c spec section 21), with
        // the writes of its hooks.
        let result = blocking(move || {
            crate::client_write::write_batch(&database, &*code, (&user, mark), crate::client_write::WriteMode::Keyed(&key), ops, request_id)
        })
        .await;
        let failure = match result {
            Ok(Ok(crate::client_write::ClientWritten::Committed(written))) => {
                Span::current().record("seq", written.seq);
                return vec![ServerMessage::WriteResult { id, ok: true, seq: Some(written.seq), error: None }];
            }
            // A keyed write never answers as a dry run; the client gets `server_error`, not a number.
            Ok(Ok(crate::client_write::ClientWritten::DryRun(_))) => WriteError::ServerError("a keyed write answered as a dry run".into()),
            Ok(Err(failure)) => failure,
            // A panic of the write's task: its text stays in the log.
            Err(failure) => WriteError::ServerError(format!("the task of the write failed: {failure}")),
        };
        Span::current().record("code", failure.code());
        vec![ServerMessage::WriteResult {
            id,
            ok: false,
            seq: None,
            error: Some(crate::client_write::write_failure_body(&failure, &logged_id)),
        }]
    }

    /// The changes of the commit for each subscription, then the `commit` marker. A queried
    /// subscription whose query has too many rows ends: it gets an `error` frame with its id, before the
    /// marker. A query that fails with a storage error (or whose task fails) sets `closing` and gives
    /// no frame: a transient failure heals when the client reconnects. The `change` frames of a subscription
    /// with a plan get their `expanded` from `prefetch` before they go out; every frame has the commit's `seq`.
    ///
    /// A commit that needs a feed query takes a permit of the change feed first. When none is free, the
    /// commit waits for one as `commit_wait`, and the connection keeps reading meanwhile.
    async fn handle_commit(&mut self, commit: Arc<Commit>) -> Vec<ServerMessage> {
        if !self.needs_feed_query(&commit) {
            return self.on_commit(&commit, None).await;
        }
        match self.hub.feed_permits.clone().try_acquire_owned() {
            Ok(permit) => self.on_commit(&commit, Some(permit)).await,
            Err(_) => {
                let (counters, permits) = (self.hub.counters.clone(), self.hub.feed_permits.clone());
                let permit = Box::pin(async move {
                    let _waiting = Tally::new(&counters, |counters| &counters.feed_waiting);
                    permits.acquire_owned().await.ok()
                });
                self.commit_wait = Some(CommitWait { commit, permit });
                Vec::new()
            }
        }
    }

    /// Handles the commit that waited for a feed permit, with the permit.
    async fn finish_commit_wait(&mut self, wait: CommitWait, permit: Option<OwnedSemaphorePermit>) -> Vec<ServerMessage> {
        let Some(permit) = permit else {
            tracing::error!("the change feed's permits are closed; the connection closes");
            self.closing = true;
            return Vec::new();
        };
        self.on_commit(&wait.commit, Some(permit)).await
    }

    /// True when `commit` makes a queried subscription of this connection run a feed query.
    fn needs_feed_query(&self, commit: &Commit) -> bool {
        let (Some(session), Some(database)) = (self.session.as_ref(), self.hub.database.get()) else { return false };
        if commit.seq <= session.last_commit {
            return false;
        }
        let queried = |subscription: &&Subscription| {
            matches!(subscription.tracking, Tracking::Queried { .. }) && commit.seq > subscription.synced_seq
        };
        if !session.subscriptions.values().any(|subscription| queried(&subscription)) {
            return false;
        }
        let schema = database.schema();
        let (touched, affected) = commit_scope_in(&schema, commit);
        session
            .subscriptions
            .values()
            .filter(queried)
            .any(|subscription| requery_for(&schema, subscription, commit, &touched, &affected).is_some())
    }

    async fn on_commit(&mut self, commit: &Commit, permit: Option<OwnedSemaphorePermit>) -> Vec<ServerMessage> {
        let mut permit = permit;
        let database = self.hub.database.get().cloned();
        let hub = self.hub.clone();
        let (Some(session), Some(database)) = (self.session.as_mut(), database) else { return Vec::new() };
        if commit.seq <= session.last_commit {
            return Vec::new();
        }
        // A signal ignores the row rules: a watch takes each commit of a collection that the user can watch now
        // (`watch_refusal`). The first such commit opens the window.
        if !session.watches.is_empty()
            && mark_watches(&mut session.watches, commit, &database.schema(), &session.user)
            && self.signal_due.is_none()
        {
            self.signal_due = Some(tokio::time::Instant::now() + hub.limits.signal_window);
        }
        // The collections whose read rule reads a touched collection: their subscriptions need a full
        // query. Only a connection with a queried subscription needs them.
        // The same set marks the aggregates of those collections dirty.
        let queried = session.subscriptions.values().any(|subscription| matches!(subscription.tracking, Tracking::Queried { .. }));
        let (touched, affected) = commit_scope(&database, commit, queried || !session.aggregates.is_empty());
        let Session { user, subscriptions, aggregates, .. } = &mut *session;
        // No query here: an aggregate that the commit can change becomes dirty, and the task loop runs it
        // when its interval has passed. A commit that its last query read already changes nothing.
        for aggregate in aggregates.values_mut() {
            aggregate.follow_commit(commit.seq, &touched, &affected);
        }
        let mut out = Vec::new();
        let mut reads = Vec::new();
        let mut ended = Vec::new();
        // One schema for the commit. The swap of an operation closes each session of the old schema (ruling 17 of plan
        // 4c); a collection that the schema no longer has gives no frame here.
        let schema = database.schema();
        for (id, subscription) in subscriptions.iter_mut() {
            if commit.seq <= subscription.synced_seq {
                if matches!(subscription.tracking, Tracking::Queried { .. }) {
                    hub.counters.skipped_commits.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
            let Some(definition) = schema.collections.get(&subscription.collection) else { continue };
            // The subscription's own frames of this commit.
            let mut own = Vec::new();
            match &mut subscription.tracking {
                Tracking::InMemory { masked_filter } => {
                    for change in commit.changes.iter().filter(|change| change.collection == subscription.collection) {
                        let event = match &subscription.keys {
                            // A `keyed` at or above this commit gave the row as it was then.
                            Some(set) if set.skips(change_id(change).as_str(), commit.seq) => None,
                            // One lookup in the set; the key field has no field read rule, so the row's value is
                            // the value that the user reads.
                            Some(set) => event_with(definition, user, change, |row| set.member(row, commit.seq)),
                            None => event_for(definition, masked_filter.as_ref(), user, change),
                        };
                        let Some((event, row, row_id)) = event else {
                            continue;
                        };
                        let id_for_delete = (event == Event::Delete).then_some(row_id);
                        own.push(ServerMessage::Change { sub: id.clone(), seq: commit.seq, event, row, id: id_for_delete, expanded: None });
                    }
                }
                Tracking::Queried { .. } => {
                    let requery = requery_for(&schema, subscription, commit, &touched, &affected);
                    if requery.is_none() {
                        // Nothing that the rows read changed: they are those of this commit too.
                        subscription.synced_seq = commit.seq;
                    }
                    let Tracking::Queried { sent, held } = &mut subscription.tracking else { continue };
                    if let Some(requery) = requery {
                        expire_derived(definition, &subscription.collection, commit, sent);
                        let query = Query {
                            database: &database,
                            user,
                            collection: &subscription.collection,
                            filter: subscription.filter.as_ref(),
                            window: subscription.window.as_ref(),
                            keys: subscription.keys.as_ref(),
                            search: subscription.search.as_ref(),
                            search_ops: hub.limits.search_ops,
                            rows_limit: hub.limits.snapshot_rows,
                            counters: &hub.counters,
                            permits: &hub.feed_permits,
                            permit: &mut permit,
                        };
                        match follow(query, id, commit.seq, (sent, held), requery, &mut own).await {
                            Ok(seq) => subscription.synced_seq = seq,
                            Err(Ended { code: "storage", .. }) => {
                                self.closing = true;
                                return Vec::new();
                            }
                            Err(failure) => {
                                ended.push((id.clone(), failure));
                                continue;
                            }
                        }
                    }
                }
            }
            if let Some(plan) = &subscription.plan {
                let first = out.len();
                reads.extend(prefetch_reads(plan, &subscription.collection, commit, &own, hub.limits.prefetch_rows, first));
            }
            out.extend(own);
        }
        if !reads.is_empty() {
            prefetch(&hub, &database, user, reads, permit.take(), &mut out).await;
        }
        for set in subscriptions.values_mut().filter_map(|subscription| subscription.keys.as_mut()) {
            set.settle(commit.seq);
        }
        for (id, Ended { code, message, limit }) in ended {
            session.remove(&id);
            out.push(with_limit(error(code, message, Some(id)), limit));
        }
        out.push(ServerMessage::Commit { seq: commit.seq });
        session.last_commit = commit.seq;
        out.extend(self.release_held());
        out.extend(self.recheck_channels(&database, commit).await);
        out
    }

    /// A `watch`: the id must be free in the space of `sub`, `agg` and `chsub`, the frame must name 1 to
    /// `MAX_WATCH_NAMES` collections, and the watch takes one place of `MAX_SUBSCRIPTIONS`. A name that the schema does
    /// not have, or whose collection has no read rule, is refused alone; a refused name is never watched later.
    fn watch(&mut self, id: String, names: &[String]) -> Vec<ServerMessage> {
        let database = match self.database() {
            Ok(database) => database,
            Err(message) => return vec![*message],
        };
        let Some(session) = self.session.as_mut() else {
            return vec![error("not_ready", "send hello first", Some(id))];
        };
        let refuse = |code: &str, message: String, id: String| {
            record_failure(code, &message);
            vec![error(code, message, Some(id))]
        };
        if let Some(holder) = session.holder(&id).or_else(|| channel_holder(&self.channel_subs, &self.pending_channels, &id)) {
            let message = format!("{holder} \"{id}\" exists already");
            return refuse("invalid_message", message, id);
        }
        let mut seen = BTreeSet::new();
        let names: Vec<&String> = names.iter().filter(|name| seen.insert(name.as_str())).collect();
        if names.is_empty() || names.len() > MAX_WATCH_NAMES {
            let message = format!("a watch names 1 to {MAX_WATCH_NAMES} collections");
            return refuse("invalid_message", message, id);
        }
        if session.live() >= MAX_SUBSCRIPTIONS {
            let message = format!("a connection holds at most {MAX_SUBSCRIPTIONS} subscriptions; send unsub or unwatch for one first");
            return refuse("too_many_subscriptions", message, id);
        }
        let schema = database.schema();
        let mut watch = Watch::default();
        let mut refused = Vec::new();
        for name in names {
            let (code, message) = match collection_name(name) {
                Ok(collection) => match watch_refusal(&schema, &collection, &session.user) {
                    Some(refusal) => refusal,
                    None => {
                        watch.names.insert(collection);
                        continue;
                    }
                },
                Err(_) => ("unknown_collection", "the schema has no such collection"),
            };
            refused.push(RefusedName { collection: name.clone(), code, message });
        }
        session.watches.insert(id.clone(), watch);
        vec![ServerMessage::Watching { id, refused }]
    }

    /// The end of a window of change signals: one `changed` for each watch with a commit in it. The rules can change
    /// while the window is open, so each name is checked again (`watch_refusal`); with no database, nothing goes out.
    fn signal_frames(&mut self) -> Vec<ServerMessage> {
        self.signal_due = None;
        let Ok(database) = self.database() else { return Vec::new() };
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let schema = database.schema();
        let user = &session.user;
        session
            .watches
            .iter_mut()
            .filter_map(|(id, watch)| {
                let mut collections: Vec<String> = std::mem::take(&mut watch.pending)
                    .iter()
                    .filter(|name| watch_refusal(&schema, name, user).is_none())
                    .map(ToString::to_string)
                    .collect();
                collections.sort_unstable();
                (!collections.is_empty()).then(|| ServerMessage::Changed { id: id.clone(), collections })
            })
            .collect()
    }

    /// The recheck of the row rules of the channel subscriptions after `commit` (plan ruling 10, spec 9.2 step 5). Each
    /// subscription whose `subscribe` rule is a row rule that the commit can change is checked again, all in one blocking
    /// task: a row that is gone ends it with `chclosed` `not_found`, a rule that no longer passes with `not_allowed`. A check
    /// that fails ends it too (`server_busy` or `storage`): a subscription that the server could not check does not stay.
    /// The frames come after the frames of the commit. A message in the channel queue of a subscription that ended here is
    /// dropped when the queue is taken (`channel_frames`), and `serve` takes the queue only when no commit waits, so a
    /// message published after this commit never goes out before this recheck.
    async fn recheck_channels(&mut self, database: &Arc<Database>, commit: &Commit) -> Vec<ServerMessage> {
        let Some(user) = self.session.as_ref().map(|session| session.user.clone()) else { return Vec::new() };
        if !self.channel_subs.values().any(|subscription| matches!(subscription.def.subscribe, ChannelRule::Row { .. })) {
            return Vec::new();
        }
        // One schema for the scope sets and the update rules.
        let schema = database.schema();
        let (touched, affected) = commit_scope_in(&schema, commit);
        let mut checks: Vec<RowRecheck> = self
            .channel_subs
            .iter()
            .filter_map(|(id, subscription)| {
                let ChannelRule::Row { collection, operation } = &subscription.def.subscribe else { return None };
                let in_scope = touched.contains(collection)
                    || affected.contains(collection)
                    || (*operation == RowCan::Update && update_rule_reads(&schema, collection, &touched));
                // A row rule with no key cannot be checked: it goes to `recheck_row`, which closes it (fail closed).
                (in_scope || subscription.key.is_none()).then(|| RowRecheck {
                    id: id.clone(),
                    serial: subscription.serial,
                    collection: collection.clone(),
                    operation: *operation,
                    key: subscription.key.clone(),
                })
            })
            .collect();
        if checks.is_empty() {
            return Vec::new();
        }
        // One order for the frames of one commit.
        checks.sort_by(|a, b| a.id.cmp(&b.id));
        let ids: Vec<(String, u64)> = checks.iter().map(|check| (check.id.clone(), check.serial)).collect();
        let reader = database.clone();
        let outcomes = match blocking(move || checks.into_iter().map(|check| recheck_row(&reader, &user, &check)).collect::<Vec<_>>()).await
        {
            Ok(outcomes) => outcomes,
            Err(failure) => {
                tracing::error!(error = %failure, "the recheck of the channel row rules did not end");
                vec![Some(RECHECK_STORAGE); ids.len()]
            }
        };
        let mut out = Vec::new();
        for ((id, serial), outcome) in ids.into_iter().zip(outcomes) {
            let Some((code, message)) = outcome else { continue };
            // The connection is not changed during the await; the serial still makes sure that it is the same subscription.
            if !self.channel_subs.get(&id).is_some_and(|subscription| subscription.serial == serial) {
                continue;
            }
            // The drop removes it from the hub's table and cancels a run of its `publish` rule.
            self.channel_subs.remove(&id);
            tracing::debug!(code, id = %shown(&id), "the recheck of its row rule closed a channel subscription");
            out.push(ServerMessage::ChClosed { id, code: code.to_string(), message: message.to_string() });
        }
        out
    }
}

/// A channel subscription with a row rule that a commit can change, to check again.
struct RowRecheck {
    id: String,
    serial: u64,
    collection: CollectionName,
    operation: RowCan,
    /// `None` cannot occur: `chsub` refuses a row rule whose key is not a row id. Such a subscription is closed.
    key: Option<String>,
}

/// The `chclosed` code and text of a recheck that could not read the database.
const RECHECK_STORAGE: (&str, &str) = ("storage", "the server could not check the rule of the channel again; send chsub again");

/// The code of a channel subscription that a change of the channel's definition ended (`Hub::recheck_channel_defs`).
const CHANNEL_CHANGED: &str = "channel_changed";

/// The text of `CHANNEL_CHANGED`.
const CHANNEL_CHANGED_MESSAGE: &str = "the definition of the channel changed or the channel is gone; send chsub again";

/// Whether the update rule of `collection` reads one of the collections of `touched`. The affected set of `commit_scope`
/// has only the collections whose read rule reads them; a row rule of `can: 'update'` also reads its update rule.
fn update_rule_reads(schema: &ferrobase_data::Schema, collection: &CollectionName, touched: &BTreeSet<&CollectionName>) -> bool {
    schema
        .collections
        .get(collection)
        .and_then(|definition| definition.rules.update.as_ref())
        .is_some_and(|rule| rule.dependencies().iter().any(|dependency| touched.contains(dependency)))
}

/// The recheck of one row rule on a reader of `database` (plan ruling 10): `None` when it still passes, else the code and
/// text of its `chclosed`. A row that does not exist is `not_found` (read with full authority, so a row that the user
/// cannot read is not `not_found`); a check that is `false` is `not_allowed`.
fn recheck_row(database: &Database, user: &User, check: &RowRecheck) -> Option<(&'static str, &'static str)> {
    let Some(key) = check.key.as_deref() else {
        tracing::error!("a channel subscription with a row rule has no key; it is closed");
        return Some(RECHECK_STORAGE);
    };
    // Two reads, not one: a delete between them gives `not_allowed` and not `not_found`. Only the code differs; the
    // subscription closes in both cases.
    match database.get_record(&Authority::Full, &check.collection, &RowId::from(key)) {
        Ok(Some(_)) => {}
        Ok(None) => return Some(("not_found", "the row of the channel key no longer exists")),
        Err(failure) => {
            tracing::warn!(error = %failure, "the recheck of the row rule of a channel could not read the row");
            return Some(RECHECK_STORAGE);
        }
    }
    let row = Row::from([("id".to_string(), Value::Text(key.to_string()))]);
    match database.check(user, check.operation.check_operation(), &check.collection, &row, None) {
        Ok(true) => None,
        Ok(false) => Some(("not_allowed", "the user may no longer subscribe to this channel")),
        Err(WriteError::Busy) => {
            Some(("server_busy", "the server is busy and could not check the rule of the channel again; send chsub again"))
        }
        Err(failure) => {
            tracing::warn!(error = %failure, "the recheck of the row rule of a channel failed");
            Some(RECHECK_STORAGE)
        }
    }
}

/// The collections that `commit` changed, and, when `dependents` is true, the collections whose read rule
/// reads one of them (their queried subscriptions need a full query, and their aggregates become dirty).
fn commit_scope<'c>(database: &Database, commit: &'c Commit, dependents: bool) -> (BTreeSet<&'c CollectionName>, BTreeSet<CollectionName>) {
    if dependents {
        return commit_scope_in(&database.schema(), commit);
    }
    (commit.changes.iter().map(|change| &change.collection).collect(), BTreeSet::new())
}

/// [`commit_scope`] with the dependents, read in `schema`: for a caller that reads the schema once for more than the
/// scope.
fn commit_scope_in<'c>(schema: &ferrobase_data::Schema, commit: &'c Commit) -> (BTreeSet<&'c CollectionName>, BTreeSet<CollectionName>) {
    let touched: BTreeSet<&CollectionName> = commit.changes.iter().map(|change| &change.collection).collect();
    let affected = touched.iter().flat_map(|collection| schema.dependents_of(collection)).collect();
    (touched, affected)
}

/// The code of a `sub` or an `agg` on a collection whose read rule follows the audit set (`audit`) with no `collection`
/// `_eq` a text in its `where` (design of the audit log, section 5.3).
pub const AUDIT_COLLECTION_REQUIRED: &str = "audit_collection_required";

/// The text of `AUDIT_COLLECTION_REQUIRED`.
const AUDIT_COLLECTION_MESSAGE: &str = "a sub or an agg on audit needs \"collection\": {\"_eq\": \"<package>/<collection>\"} in its where";

/// The refusal of a `sub` or an `agg` on `definition` with `filter`: `Some` when the read rule of the collection follows the
/// audit set and the filter names no collection address ([`audit_target_of`]).
fn audit_collection_refusal(definition: &ferrobase_data::Collection, filter: Option<&Expr>) -> Option<&'static str> {
    let follows = definition.rules.read.as_ref().is_some_and(RowRule::holds_audit_target);
    (follows && audit_target_of(filter).is_none()).then_some(AUDIT_COLLECTION_MESSAGE)
}

/// The value of a `collection` `_eq` a text that the filter requires: the filter itself, or a part of an `_and` of it (at
/// any depth). Each row of the filter has this collection address.
fn audit_target_of(filter: Option<&Expr>) -> Option<&str> {
    match filter? {
        Expr::Eq(field, value) => match (&**field, &**value) {
            (Expr::Field(name), Expr::Value(ferrobase_data::Scalar::Text(target))) if name == "collection" => Some(target.as_str()),
            _ => None,
        },
        Expr::And(parts) => parts.iter().find_map(|part| audit_target_of(Some(part))),
        _ => None,
    }
}

/// The feed query that `commit` needs for a queried subscription: a full query when a dependency of its
/// rule changed, an id query when only rows of its collection changed, else none.
///
/// A subscription whose read rule follows the audit set (`audit`) has `collection` `_eq` a target in its filter
/// (`subscribe` refuses it otherwise): only its rows of that collection can change. It gets a full query only when the
/// commit touched [`ferrobase_data::Schema::audit_scope`] of the target, and an id query only for the changed rows of
/// `audit` of that target: a commit of another registered collection, which writes its own `audit` rows, queries nothing.
fn requery_for(
    schema: &ferrobase_data::Schema,
    subscription: &Subscription,
    commit: &Commit,
    touched: &BTreeSet<&CollectionName>,
    affected: &BTreeSet<CollectionName>,
) -> Option<Requery> {
    let follows =
        schema.collections.get(&subscription.collection).and_then(|c| c.rules.read.as_ref()).is_some_and(RowRule::holds_audit_target);
    if let Some(target) = audit_target_of(subscription.filter.as_ref()).filter(|_| follows) {
        if schema.audit_scope(target).iter().any(|collection| touched.contains(collection)) {
            return Some(Requery::Full);
        }
        let ids: BTreeSet<RowId> = commit
            .changes
            .iter()
            .filter(|change| change.collection == subscription.collection && audit_row_of(change, target))
            .map(change_id)
            .collect();
        return (!ids.is_empty()).then_some(Requery::Ids(ids));
    }
    if affected.contains(&subscription.collection) {
        Some(Requery::Full)
    } else if touched.contains(&subscription.collection) {
        Some(Requery::Ids(changed_ids(commit, &subscription.collection).into_iter().collect()))
    } else {
        None
    }
}

/// True when the changed `audit` row can be a row of `target`: its old or its new row has that `collection`, or neither
/// is known (a value that does not convert): then the id query looks.
fn audit_row_of(change: &ferrobase_data::Change, target: &str) -> bool {
    let of = |row: &Row| matches!(row.get("collection"), Some(Value::Text(collection)) if collection == target);
    match (change.old.row(), change.new.as_ref()) {
        (None, None) => true,
        (old, new) => old.is_some_and(of) || new.is_some_and(of),
    }
}

/// One read of the prefetch of a commit (spec section 10.3): the rows of some `change` frames of one
/// subscription, which need the same nodes of its plan.
struct PrefetchRead {
    plan: ExpandPlan,
    collection: CollectionName,
    /// The depth-1 forward link fields whose nodes the frames need; `None` for every node (an insert).
    only: Option<BTreeSet<String>>,
    /// The places of the frames in the commit's frames, in the order of `rows`.
    frames: Vec<usize>,
    rows: Vec<Row>,
}

/// The places of the frames of one read of the prefetch, and their rows, in the same order.
type PrefetchGroup = (Vec<usize>, Vec<Row>);

/// The reads of the prefetch for the `change` frames `own` of a subscription with `plan` of `collection`,
/// whose places in the commit's frames start at `first`. An `insert` (also of a row that enters the
/// subscription by an update) needs every node. An `update` that changed the value of a depth-1 forward link
/// field needs the nodes under the changed fields; any other `update` and a `delete` need none, nor does an
/// `update` of a queried subscription whose row has no change in this commit (its query read a later state).
/// At most `most` frames get an `expanded`, the first ones. The frames that need the same nodes share one
/// read.
fn prefetch_reads(
    plan: &ExpandPlan,
    collection: &CollectionName,
    commit: &Commit,
    own: &[ServerMessage],
    most: usize,
    first: usize,
) -> Vec<PrefetchRead> {
    let changes: HashMap<RowId, &ferrobase_data::Change> =
        commit.changes.iter().filter(|change| &change.collection == collection).map(|change| (change_id(change), change)).collect();
    let mut groups: BTreeMap<Option<BTreeSet<String>>, PrefetchGroup> = BTreeMap::new();
    let wanted = own.iter().enumerate().filter_map(|(place, frame)| {
        let ServerMessage::Change { event, row: Some(row), .. } = frame else { return None };
        let only = match event {
            Event::Insert => None,
            Event::Update => {
                let change = changes.get(&id_of(row))?;
                let changed = changed_links(plan, change.old.row()?, change.new.as_ref()?);
                if changed.is_empty() {
                    return None;
                }
                Some(changed)
            }
            Event::Delete => return None,
        };
        Some((place, row, only))
    });
    for (place, row, only) in wanted.take(most) {
        let (frames, rows) = groups.entry(only).or_default();
        frames.push(first + place);
        rows.push(row.clone());
    }
    groups
        .into_iter()
        .map(|(only, (frames, rows))| PrefetchRead { plan: plan.clone(), collection: collection.clone(), only, frames, rows })
        .collect()
}

/// Runs the reads of the prefetch of a commit and puts the nodes of each row into its frame of `out`
/// (`expand::split`). The reads run on one blocking thread under one permit of the feed queries, which they
/// take only when one is free: with none free, the frames go out without `expanded` (the prefetch never waits
/// and never queues). A read that fails leaves its frames without `expanded`: the client gets the related
/// rows through its key subscriptions. The reads share one byte budget, the byte bound of `Limits::expand`,
/// in frame order (the rows of their nodes as JSON); a read after the budget is spent does not run. The
/// `expanded` of all frames of the commit share a second budget of the same size, counted after the split: a
/// split gives each row the whole subtree that it reaches, so rows that share a related row would each carry it.
///
/// `held` is the permit of the commit's feed queries, when it has one: the prefetch runs on it, so that one
/// commit takes one permit of the change feed.
async fn prefetch(
    hub: &Hub,
    database: &Arc<Database>,
    user: &User,
    reads: Vec<PrefetchRead>,
    held: Option<OwnedSemaphorePermit>,
    out: &mut [ServerMessage],
) {
    let Some(permit) = held.or_else(|| hub.feed_permits.clone().try_acquire_owned().ok()) else {
        tracing::debug!(reads = reads.len(), "no free feed permit: the change frames go out without expanded");
        return;
    };
    let (database, user, limits, counters) = (database.clone(), user.clone(), hub.limits.expand_limits(), hub.counters.clone());
    let mut reads = reads;
    reads.sort_by_key(|read| read.frames.first().copied());
    // The reads take one byte budget too, in frame order, so that the rows held at once stay bounded: each
    // read may use what the reads before it left (a node that does not fit is left out whole, spec section
    // 10.4), and once nothing is left the later reads do not run.
    let done = blocking(move || {
        let _permit = permit;
        let mut left = limits.bytes;
        reads
            .into_iter()
            .map(|read| {
                if left == 0 {
                    return (read, None);
                }
                counters.prefetch_queries.fetch_add(1, Ordering::Relaxed);
                let bounded = ExpandLimits { bytes: left, ..limits };
                let nodes = database.expand_rows(&user, &read.collection, &read.rows, &read.plan, read.only.as_ref(), bounded);
                if let Ok(nodes) = &nodes {
                    let size: usize = nodes.iter().map(|node| json_bytes(&node.rows)).fold(0, usize::saturating_add);
                    left = left.saturating_sub(size);
                }
                (read, Some(nodes))
            })
            .collect::<Vec<_>>()
    })
    .await;
    let done = match done {
        Ok(done) => done,
        Err(failure) => {
            tracing::warn!(error = %failure, "the prefetch task failed: the change frames go out without expanded");
            return;
        }
    };
    // The frames take one byte budget, in their order: the first whose `expanded` does not fit, and every later
    // one, get none. A row's nodes are split out of its read only when its frame comes up.
    let mut wanted: Vec<(usize, usize, usize)> = Vec::new();
    let mut reads = Vec::with_capacity(done.len());
    for (index, (read, nodes)) in done.into_iter().enumerate() {
        let nodes = match nodes {
            Some(Ok(nodes)) => {
                wanted.extend(read.frames.iter().enumerate().map(|(row, place)| (*place, index, row)));
                nodes
            }
            Some(Err(failure)) => {
                tracing::warn!(error = %failure, code = failure.code(), "a prefetch read failed: its change frames go out without expanded");
                Vec::new()
            }
            None => {
                tracing::debug!(frames = read.frames.len(), "the byte budget of the commit's reads is spent: a read did not run");
                Vec::new()
            }
        };
        reads.push((read, nodes));
    }
    wanted.sort_unstable();
    let mut left = hub.limits.expand.bytes;
    for (place, index, row) in wanted {
        let (read, nodes) = &reads[index];
        let Some(row_nodes) = split(&read.plan, std::slice::from_ref(&read.rows[row]), nodes).pop() else { continue };
        let frame_nodes = expanded(&read.plan, row_nodes);
        let bytes = json_bytes(&frame_nodes);
        if bytes > left {
            tracing::debug!(place, bytes, left, "the expanded of a commit's change frames passed its byte budget");
            break;
        }
        left -= bytes;
        if let Some(ServerMessage::Change { expanded: slot, .. }) = out.get_mut(place) {
            *slot = Some(frame_nodes);
        }
    }
}

/// The bytes of `value` as JSON, as the socket carries it; `usize::MAX` when it does not serialize.
fn json_bytes(value: &impl serde::Serialize) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0,
        Err(_) => usize::MAX,
    }
}

/// The subscription that a change-feed query reads.
struct Query<'a> {
    database: &'a Arc<Database>,
    user: &'a User,
    collection: &'a CollectionName,
    filter: Option<&'a Expr>,
    /// The window of an ordered subscription; its range is passed apart from the client's filter.
    window: Option<&'a Window>,
    /// The set of a key subscription: a full query reads the rows of its values, an id query keeps the
    /// rows whose value is in it. The read is at or above the `seq` of every `keyed` that the connection
    /// sent, so every value of the set is live for it, also for a commit at or below such a `seq`.
    keys: Option<&'a KeySet>,
    /// The search of a subscription with `search`, whose `window` is always `Some`: a full query is
    /// `Database::search_window`, an id query `search_window_ids`.
    search: Option<&'a CheckedSearch>,
    /// The budget of each query of a search (`Limits::search_ops`).
    search_ops: u64,
    /// The most rows that the subscription holds (`Limits::snapshot_rows`).
    rows_limit: usize,
    counters: &'a Arc<Counters>,
    /// The permit of the commit, which each query of the commit uses in turn (`handle_commit`).
    permit: &'a mut Option<OwnedSemaphorePermit>,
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
/// this one sent already), and a later dependency change still makes its full query. A full query of a
/// collection with a field read rule and a derived field returns `seq` too (ruling 65).
///
/// # Errors
///
/// `Ended` when the query fails, or when the subscription would hold more than `Limits::snapshot_rows`
/// rows (`too_many_rows`; no frame of this diff goes out then). A `storage` failure is also logged; the caller then closes the connection.
async fn follow(
    query: Query<'_>,
    sub: &str,
    seq: u64,
    (sent, held): (&mut BTreeMap<RowId, u64>, &mut BTreeMap<RowId, String>),
    requery: Requery,
    out: &mut Vec<ServerMessage>,
) -> Result<u64, Ended> {
    let (database, user, collection, filter, window) =
        (query.database.clone(), query.user.clone(), query.collection.clone(), query.filter.cloned(), query.window.cloned());
    let keys = query.keys.map(|set| (set.key().clone(), set.values()));
    let (search, search_ops) = (query.search.cloned(), query.search_ops);
    let (kind, scope) = match requery {
        Requery::Full => {
            query.counters.full_queries.fetch_add(1, Ordering::Relaxed);
            ("full", None)
        }
        Requery::Ids(ids) => {
            query.counters.id_queries.fetch_add(1, Ordering::Relaxed);
            ("ids", Some(ids))
        }
    };
    let ids: Option<Vec<RowId>> = scope.as_ref().map(|ids| ids.iter().cloned().collect());
    // The permit moves into the blocking task, so it is held exactly while the query runs, also when
    // the connection's task ends meanwhile.
    // The commit's permit (`handle_commit`). It is gone only after a query of this commit panicked: then
    // this query waits for a permit.
    let permit = match query.permit.take() {
        Some(permit) => permit,
        None => {
            let waiting = Tally::new(query.counters, |counters| &counters.feed_waiting);
            let acquired = query.permits.clone().acquire_owned().await;
            drop(waiting);
            let Ok(permit) = acquired else {
                return Err(end_with(query.collection, kind, "storage", "the change feed's permits are closed".to_string(), None));
            };
            permit
        }
    };
    let result = blocking(move || {
        let answer = match (ids, window) {
            // A search is always ordered (`subscribe` refuses one with no `orderBy` or no `limit`).
            (None, Some(window)) if let Some(search) = &search => {
                database.search_window(&user, &collection, filter.as_ref(), search, &window, search_ops)
            }
            (Some(ids), Some(window)) if let Some(search) = &search => {
                database.search_window_ids(&user, &collection, filter.as_ref(), search, &window, &ids, search_ops)
            }
            (_, None) if search.is_some() => Err(QueryError::InvalidSearch(SearchError::Shape(NEEDS_ORDER_AND_LIMIT))),
            (None, _) if let Some((key, values)) = keys => database.query_keys(&user, &key, &values),
            // The key field has no field read rule: the projected rows carry it, and the caller keeps those of the set.
            (Some(ids), _) if keys.is_some() => database.query_ids(&user, &collection, None, &ids),
            (None, None) => database.query(&user, &collection, filter.as_ref()),
            (Some(ids), None) => database.query_ids(&user, &collection, filter.as_ref(), &ids),
            (None, Some(window)) => database.query_window(&user, &collection, filter.as_ref(), &window),
            (Some(ids), Some(window)) => database.query_window_ids(&user, &collection, filter.as_ref(), &window, &ids),
        };
        // The permit goes back to the commit for its next query.
        (answer, permit)
    })
    .await
    .map(|(answer, permit)| {
        *query.permit = Some(permit);
        answer
    });
    let mut snapshot = match result {
        Ok(Ok(snapshot)) => snapshot,
        Ok(Err(failure)) => {
            return Err(end_with(query.collection, kind, failure.code(), failure.to_string(), query_limit(&failure, Limit::Subscription)));
        }
        Err(failure) => return Err(end_with(query.collection, kind, "storage", failure.to_string(), None)),
    };
    if let Some(set) = query.keys {
        // Every value of the set is live for this read: it is later than the answer of each value.
        snapshot.rows.retain(|row| set.value_of(row).is_some_and(|value| set.contains(value)));
        for row in &snapshot.rows {
            if let Some(value) = set.value_of(row) {
                held.insert(id_of(row), value.to_string());
            }
        }
    }
    if snapshot.seq > seq {
        query.counters.ahead_reads.fetch_add(1, Ordering::Relaxed);
        if snapshot.seq < query.counters.latest_commit.load(Ordering::Relaxed) {
            query.counters.partly_ahead_reads.fetch_add(1, Ordering::Relaxed);
        }
    }
    let rows = snapshot.rows.len();
    let mut frames = Vec::new();
    let schema = query.database.schema();
    let Some(definition) = schema.collections.get(query.collection) else {
        return Err(end_with(query.collection, kind, "unknown_collection", format!("unknown collection \"{}\"", query.collection), None));
    };
    let counts = diff(definition, sub, seq, sent, snapshot.rows, scope.as_ref(), &mut frames);
    held.retain(|row, _| sent.contains_key(row));
    // An id query has no row limit: rows that enter one by one can take the subscription past it.
    if sent.len() > query.rows_limit {
        let failure = QueryError::TooManyRows { limit: query.rows_limit };
        return Err(end_with(query.collection, kind, failure.code(), failure.to_string(), Some(Limit::Subscription)));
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
    // With a field read rule the fingerprint of a row has no `_version`, and no row holds a derived field: a later
    // commit that wrote only the derived field must still be handled (`expire_derived`), or the client keeps an old
    // `_version` (ruling 65).
    let version_needs_each_commit =
        definition.fields.values().any(|field| field.read.is_some()) && definition.fields.values().any(|field| field.derived);
    Ok(if scope.is_some() || version_needs_each_commit { seq } else { snapshot.seq.max(seq) })
}

/// Logs the end of a queried subscription (names and codes only) and gives its `error` frame's content.
pub(crate) fn end_with(collection: &CollectionName, kind: &str, code: &'static str, message: String, limit: Option<Limit>) -> Ended {
    if code == "storage" {
        tracing::error!(collection = %collection, kind, code, "a change-feed query failed; the connection closes");
    } else {
        tracing::debug!(collection = %collection, kind, code, "a subscription ends");
    }
    Ended { code, message, limit }
}

async fn next_commit(commits: &mut Option<mpsc::Receiver<Arc<Commit>>>) -> Option<Arc<Commit>> {
    match commits {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// Ends when the hub has dropped the connection: with the close of a revoke or of `Hub::close_all`, or with none when
/// the connection fell behind (the hub dropped its feed).
async fn dropped_by_hub(closed: &mut Option<oneshot::Receiver<HubClose>>) -> Option<HubClose> {
    match closed {
        Some(receiver) => receiver.await.ok(),
        None => std::future::pending().await,
    }
}

/// The frames of a turn after a hub close (fail closed): only the `error`s of an auth refusal with a frame id (a
/// refused `token` frame, or a frame that the actor check refused), which tell the client why it closes. Commits,
/// results, channel messages and all other frames, other errors too, are dropped: data that the turn made must not reach
/// a revoked client.
fn only_auth_refusals(mut outgoing: Vec<ServerMessage>) -> Vec<ServerMessage> {
    let refusals = [AuthRefusal::SessionEnded, AuthRefusal::UserDisabled, AuthRefusal::InvalidToken, AuthRefusal::TokenExpired];
    outgoing.retain(
        |frame| matches!(frame, ServerMessage::Error { code, id: Some(_), .. } if refusals.iter().any(|refusal| refusal.code() == code)),
    );
    outgoing
}

/// The close of a connection that the hub dropped: the code of a revoke, or 1013 for one that fell behind.
async fn close_dropped(socket: &mut Socket, connection: &mut Connection, revoke: Option<HubClose>, commit_buffer: usize) {
    match revoke {
        Some(HubClose { code, reason }) => {
            tracing::debug!(code, reason, "closing a connection of a revoke");
            close(socket, connection, code, reason).await;
        }
        None => {
            log_dropped(commit_buffer);
            close(socket, connection, CLOSE_TRY_AGAIN, "fell_behind").await;
        }
    }
}

/// An end of a connection that the hub made, read with no wait: the ends of the first arms of the loop of `serve`
/// (`hub_stopped`, `generation_closed`, `dropped_by_hub`), in their order.
enum HubEnd {
    Stopped(u16, &'static str),
    Generation,
    Dropped(Option<HubClose>),
}

impl HubEnd {
    /// The end that the hub made, or `None`. Each call of the hub that has returned is seen: `Hub::close_all` and
    /// `Hub::close_generation` set their watch, and each drop from the index (a revoke, a raise, a connection that fell
    /// behind) sets `dropped` under the lock of the index.
    fn now(
        stop: &watch::Receiver<Option<(u16, &'static str)>>,
        generation_closes: &watch::Receiver<u64>,
        dropped: Option<&AtomicBool>,
        closed: &mut Option<oneshot::Receiver<HubClose>>,
        connections: &Connections,
    ) -> Option<HubEnd> {
        if let Some((code, reason)) = *stop.borrow() {
            return Some(HubEnd::Stopped(code, reason));
        }
        // An error is a hub that has gone, which cannot be while this task holds it.
        if generation_closes.has_changed().unwrap_or(false) {
            return Some(HubEnd::Generation);
        }
        if !dropped.is_some_and(|dropped| dropped.load(Ordering::SeqCst)) {
            return None;
        }
        // The flag is set before the close is sent, both under the lock of the index: once the lock is free, the close
        // of a revoke is in the channel. A feed dropped with no close (one that fell behind) gives none.
        drop(locked(connections));
        Some(HubEnd::Dropped(closed.as_mut().and_then(|closed| closed.try_recv().ok())))
    }

    /// Closes the socket with the code and the reason of this end, as the arm of the loop does.
    async fn close(self, socket: &mut Socket, connection: &mut Connection, commit_buffer: usize) {
        match self {
            HubEnd::Stopped(code, reason) => close(socket, connection, code, reason).await,
            HubEnd::Generation => close(socket, connection, GENERATION_CHANGED.code, GENERATION_CHANGED.reason).await,
            HubEnd::Dropped(revoke) => close_dropped(socket, connection, revoke, commit_buffer).await,
        }
    }
}

fn log_dropped(commit_buffer: usize) {
    tracing::warn!(commit_buffer, "closing a connection that fell behind by a full commit buffer; the client reconnects");
}

/// Ends when the hub closes all its sockets (`Hub::close_all`), with the close code and reason. It sees a call
/// that came before the wait began too.
async fn hub_stopped(stop: &mut watch::Receiver<Option<(u16, &'static str)>>) -> (u16, &'static str) {
    match stop.wait_for(Option::is_some).await.map(|stopped| *stopped) {
        Ok(Some(stopped)) => stopped,
        // The hub lives as long as this task (the task holds it), so its sender is never dropped first.
        Ok(None) | Err(_) => std::future::pending().await,
    }
}

/// Ends when the hub closed each socket for a new generation (`Hub::close_generation`) after this task's socket was
/// accepted. It sees a call that came before the wait began too.
async fn generation_closed(closes: &mut watch::Receiver<u64>) {
    // The hub lives as long as this task (the task holds it), so its sender is never dropped first.
    if closes.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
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
    drain_until(socket, tokio::time::Instant::now() + DRAIN_TIME).await;
}

/// [`drain`] until `deadline`.
async fn drain_until(socket: &mut Socket, deadline: tokio::time::Instant) {
    let mut buffer = [0_u8; 4096];
    while let Ok(Ok(read)) = tokio::time::timeout_at(deadline, socket.get_mut().read(&mut buffer)).await {
        if read == 0 {
            return;
        }
    }
}

/// A place of the closing budget (`Hub::close_places`), held from the close frame until the socket is dropped.
struct ClosePlace {
    permit: Option<OwnedSemaphorePermit>,
    slots: Arc<Slots>,
}

impl Drop for ClosePlace {
    fn drop(&mut self) {
        // The permit goes back before the tests that wait in `Hub::until` look again.
        drop(self.permit.take());
        self.slots.changed();
    }
}

/// Releases all that the connection holds but its socket (`Connection::release`: its places in the limits,
/// its session, its queues and the permits it waits for), then sends the close frame of `code` and
/// `reason`. The release comes first: a client that reads the close frame and connects again at once must
/// find its places free, and a closing socket holds nothing that the limits bound. The send takes a place
/// of the closing budget (`connection.close_place`, kept until the socket is dropped); with none free the
/// server tries the frame once, with no wait, and the task ends and drops the socket. A client that has
/// gone, or does not read, gets no close frame.
///
/// After a close frame that went out, the server does the close handshake (RFC 6455, section 7.1.1): it reads until
/// the client's close frame or the end of the socket (`read_until_client_close`), and only then drops the socket. A
/// socket dropped with an unread byte (a `ping` of the client that crossed the close frame) ends with a reset, and a
/// reset can erase the close frame before the client reads it.
async fn close(socket: &mut Socket, connection: &mut Connection, code: u16, reason: &'static str) {
    if send_close(socket, connection, code, reason).await {
        read_until_client_close(socket, &connection.hub).await;
    }
}

/// The first part of [`close`]: the release and the close frame, with no handshake. True when the close frame went
/// out with a place of the closing budget.
async fn send_close(socket: &mut Socket, connection: &mut Connection, code: u16, reason: &'static str) -> bool {
    connection.release();
    let frame = Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.into() }));
    let Ok(permit) = connection.hub.close_places.clone().try_acquire_owned() else {
        tracing::debug!(max = connection.hub.limits.max_closing_sockets, "the closing budget is full: the socket is dropped with no wait");
        // One poll: the frame goes out only when the socket takes it at once.
        let _ = socket.send(frame).now_or_never();
        return false;
    };
    connection.close_place = Some(ClosePlace { permit: Some(permit), slots: connection.hub.slots.clone() });
    // A failed send means the client has gone, and a send past the time means it does not read: no handshake then.
    let sent = matches!(tokio::time::timeout(CLOSE_SEND_TIME, socket.send(frame)).await, Ok(Ok(())));
    #[cfg(feature = "test-support")]
    wait_after_close_frame(&connection.hub).await;
    sent
}

/// The close handshake after the server's close frame: reads and drops the client's frames until its close frame, the
/// end of the socket, a failure, or `DRAIN_TIME` (the bound of a socket in the closing budget). The WebSocket layer
/// answers no `ping` after a close frame. A frame over the limit stops the frame reads; its rest is drained as bytes.
async fn read_until_client_close(socket: &mut Socket, hub: &Hub) {
    // Only the probe of the tests reads the hub here.
    #[cfg(not(feature = "test-support"))]
    let _ = hub;
    let deadline = tokio::time::Instant::now() + DRAIN_TIME;
    loop {
        match tokio::time::timeout_at(deadline, socket.next()).await {
            Ok(Some(Ok(frame))) => {
                #[cfg(feature = "test-support")]
                {
                    hub.slots.probe.after_close_reads.fetch_add(1, Ordering::SeqCst);
                    hub.slots.changed();
                }
                if matches!(frame, Message::Close(_)) {
                    return;
                }
            }
            Ok(Some(Err(failure))) if frame_too_large(&failure) => {
                drain_until(socket, deadline).await;
                return;
            }
            Err(_) | Ok(None | Some(Err(_))) => return,
        }
    }
}

/// Sends the messages, one frame each. False when the client has gone or did not take a frame for `patience`. Once
/// the hub has dropped the connection (`dropped`, also during the send), only `error` frames go out: no data goes to
/// a connection that a revoke ended. An `error` carries no row, and it can be the answer that ended the connection (a
/// refused `token` frame ends its own session). The binary Yjs frames `binary` go after the text frames, in order; none
/// goes to a dropped connection (a binary frame can carry document content).
async fn send_all(
    socket: &mut Socket,
    messages: Vec<ServerMessage>,
    binary: Vec<bytes::Bytes>,
    patience: std::time::Duration,
    dropped: Option<&AtomicBool>,
) -> bool {
    let is_dropped = || dropped.is_some_and(|dropped| dropped.load(Ordering::SeqCst));
    let send = async {
        for message in messages {
            if is_dropped() && !matches!(message, ServerMessage::Error { .. }) {
                continue;
            }
            let Ok(text) = serde_json::to_string(&message) else { return false };
            if socket.send(Message::text(text)).await.is_err() {
                return false;
            }
        }
        for frame in binary {
            if is_dropped() {
                break;
            }
            if socket.send(Message::binary(frame)).await.is_err() {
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

async fn serve(
    mut socket: Socket,
    hub: Arc<Hub>,
    id: u64,
    slot: SocketSlot,
    client: Option<IpAddr>,
    mut generation_closes: watch::Receiver<u64>,
) {
    #[cfg(feature = "test-support")]
    let task = LiveTask::start(hub.slots.clone());
    tracing::debug!("connection opened");
    let limits = hub.limits.clone();
    let opened = tokio::time::Instant::now();
    let began = std::time::Instant::now();
    let bucket = TokenBucket::new(limits.rate_per_second, limits.rate_burst, began.elapsed());
    // The binary bucket and the transfer times run on the hub's clock, so a test moves them with no wait.
    let yjs = ConnYjs::new(&limits.yjs, hub.rooms().now(), limits.commit_buffer);
    let mut connection = Connection {
        id,
        hub,
        session: None,
        share: None,
        new_commits: None,
        dropped: None,
        commits: None,
        queued: VecDeque::new(),
        pending: None,
        commit_wait: None,
        rerun: None,
        queued_frames: VecDeque::new(),
        closing: false,
        close_with: None,
        calls: JoinSet::new(),
        call_ids: HashSet::new(),
        channel_queue: Arc::new(ChannelQueue::new(limits.channel_queue)),
        channel_subs: HashMap::new(),
        pending_channels: HashMap::new(),
        channel_rules: JoinSet::new(),
        signal_due: None,
        next_channel_rule: 0,
        next_channel_serial: 0,
        places: Places { socket: Some(slot), user: None, share: None },
        close_place: None,
        expiry: None,
        bucket,
        began,
        client,
        yjs,
    };
    let mut closed = None;
    // `Hub::close_all`, also for a socket with no `hello` yet (no feed of commits, so no `closed`).
    let mut stop = connection.hub.stop.subscribe();
    // `Hub::recheck_channel_defs`; a change before this point is not one for this connection (it has no subscription).
    let mut channel_defs = connection.hub.channel_defs.subscribe();
    // `Hub::on_rules`; a change before this point is not one for this connection (it has no subscription).
    let mut rule_changes = connection.hub.rule_changes.subscribe();
    // `Hub::end_signal_windows`, which only a test calls.
    let mut signal_ends = connection.hub.signal_ends.subscribe();
    let commit_buffer = limits.commit_buffer;
    // The client frames that wait while the connection is busy; past it the task stops reading the socket.
    let frame_queue_bound = usize::try_from(limits.rate_burst).unwrap_or(usize::MAX).max(1);
    // The server's own WebSocket ping: a browser answers it with no code of the page, and the pong is a frame.
    let mut pings = tokio::time::interval_at(opened + limits.ping_interval, limits.ping_interval);
    pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_frame = opened;
    loop {
        // An end of the hub that came during the last turn (while an arm of the select below ran, or after the select had
        // polled its first arms) closes now, before the queued work: no queued commit or frame is handled after it.
        if let Some(end) = HubEnd::now(&stop, &generation_closes, connection.dropped.as_deref(), &mut closed, &connection.hub.connections) {
            end.close(&mut socket, &mut connection, commit_buffer).await;
            break;
        }
        // A socket with no session must send a valid `hello` within the pre-hello time of its opening,
        // whatever else it sends; after that, the idle time runs from the last frame. A share connection
        // (spec 14.5) has no session: its `hello` made its share state.
        let said_hello = connection.session.is_some() || connection.share.is_some();
        let (deadline, reason) =
            if said_hello { (last_frame + limits.idle_timeout, "idle") } else { (opened + limits.pre_hello_timeout, "no_hello") };
        // The select below takes a ready frame before the time, so a socket that sends frames all the time
        // and no valid `hello` is closed here.
        if !said_hello && tokio::time::Instant::now() >= deadline {
            tracing::debug!("closing a socket that sent no valid hello in time");
            close(&mut socket, &mut connection, CLOSE_IDLE, reason).await;
            break;
        }
        // Queued work first, one item at a time, so that the frames of one commit go out before the next is
        // handled: the queued commits, then the queued frames of the client.
        let queued_work = if let Some(commit) = connection.next_queued_commit() {
            Some(connection.handle_commit(commit).await)
        } else if let Some(frame) = connection.next_queued_frame() {
            #[cfg(feature = "test-support")]
            wait_at_frame(&connection.hub).await;
            if let Some(end) =
                HubEnd::now(&stop, &generation_closes, connection.dropped.as_deref(), &mut closed, &connection.hub.connections)
            {
                end.close(&mut socket, &mut connection, commit_buffer).await;
                break;
            }
            Some(match frame {
                QueuedFrame::Text(text) => connection.on_text(&text).await,
                QueuedFrame::Binary(bytes) => connection.on_binary(bytes).await,
            })
        } else {
            None
        };
        let busy = connection.busy();
        // A re-run whose aggregate ended (`unsub`, or an id given to a new aggregate) is dropped, and its permit with it.
        connection.drop_stale_rerun();
        // The time of the first dirty aggregate's next query; it waits while a re-run is in flight.
        let aggregate_due = connection.next_aggregate_run().filter(|_| connection.rerun.is_none());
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
            let yjs_due = connection.yjs.due_ms(connection.hub.rooms().limits().transfer_idle);
            let yjs_clock = connection.hub.rooms().clock();
            let yjs_wait = async move {
                match yjs_due {
                    Some(at_ms) => yjs_clock.sleep_until(at_ms).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
            biased;
            (code, reason) = hub_stopped(&mut stop) => {
                close(&mut socket, &mut connection, code, reason).await;
                break;
            }
            () = generation_closed(&mut generation_closes) => {
                close(&mut socket, &mut connection, GENERATION_CHANGED.code, GENERATION_CHANGED.reason).await;
                break;
            }
            revoke = dropped_by_hub(&mut closed) => {
                close_dropped(&mut socket, &mut connection, revoke, commit_buffer).await;
                break;
            }
            () = expired(&mut connection.expiry), if connection.expiry.is_some() => {
                // A share credential that ends is an expired token (spec 2d section 14.5): 4002, as an access token.
                let (code, reason) =
                    if connection.share.is_some() { (CLOSE_AUTH, "token_expired") } else { (CLOSE_SESSION_ENDED, "session_ended") };
                tracing::debug!(code, "closing a connection whose session or share credential expired");
                close(&mut socket, &mut connection, code, reason).await;
                break;
            }
            // A change of the channel definitions (plan 2d-2, ruling AF) before the socket and the channel queue: when a
            // `chpub` frame or a queued message is ready at the same turn, the recheck goes first. (A frame that waited in
            // `queued_frames` while the connection was busy is handled before the next turn.)
            Ok(()) = channel_defs.changed() => {
                connection.recheck_channel_defs()
            }
            // Before the pending query: a `sub` whose query read the old rule must not become live after the change.
            Ok(()) = rule_changes.changed() => {
                connection.rules_changed();
                Vec::new()
            }
            result = pending_result(&mut connection.pending), if connection.pending.is_some() => {
                match (connection.pending.take(), result) {
                    (Some(PendingQuery::Sub(pending)), QueryResult::Sub(result)) => connection.finish_sub(*pending, result),
                    (Some(PendingQuery::Agg(pending)), QueryResult::Agg(result)) => connection.finish_agg(*pending, result),
                    (Some(PendingQuery::Keys(pending)), QueryResult::Keys(result)) => connection.finish_keys(*pending, result),
                    // The result is of the kind of the slot that made it: no other pair occurs. Should one
                    // occur, the pending query is dropped: say so loudly, as its client never gets an answer.
                    (pending, _) => {
                        tracing::error!(slot = pending.as_ref().map(PendingQuery::kind), "a pending query's result does not fit its slot; it is dropped");
                        debug_assert!(pending.is_none(), "a pending query's result does not fit its slot");
                        Vec::new()
                    }
                }
            }
            permit = commit_permit(&mut connection.commit_wait), if connection.commit_wait.is_some() => {
                match connection.commit_wait.take() {
                    Some(wait) => connection.finish_commit_wait(wait, permit).await,
                    None => Vec::new(),
                }
            }
            // The re-run's answer, then the re-run timer, both before the socket and the commits: a stream of
            // commits or frames that is always ready must not keep a due aggregate from its re-run, nor its answer
            // from the client. Neither starves the socket or the commits: the answer is ready once for each re-run,
            // and the timer starts a re-run only when none is in flight, which then takes a query's time. The
            // answer is a send of its own, between two turns of the loop, so it never lies between a commit's
            // `change` frames and its `commit` frame.
            result = rerun_result(&mut connection.rerun), if connection.rerun.is_some() => {
                match connection.rerun.take() {
                    Some(rerun) => connection.finish_rerun(rerun, result),
                    None => Vec::new(),
                }
            }
            () = tokio::time::sleep_until(aggregate_due.unwrap_or_else(tokio::time::Instant::now)), if aggregate_due.is_some() => {
                connection.start_rerun();
                Vec::new()
            }
            // The end of a Yjs open (spec 12.3), before the socket: a stream of frames must not keep a `state_reply` from
            // its client. The open is pending work of the connection: the other arms go on while it loads.
            Some(done) = connection.yjs.opens.next(), if !connection.yjs.opens.is_empty() => {
                connection.finish_open(done).await
            }
            // The end of a Yjs update (I-4): pending work of the connection, as an open is, so that pings and commits go on
            // while it waits for the work lock of its room.
            Some(done) = connection.yjs.updates.next(), if !connection.yjs.updates.is_empty() => {
                connection.finish_update(done).await
            }
            // The end of a window of change signals, before the socket and the commits, as the re-run timer: a stream
            // that is always ready must not hold a signal back.
            () = tokio::time::sleep_until(connection.signal_due.unwrap_or_else(tokio::time::Instant::now)), if connection.signal_due.is_some() => {
                connection.signal_frames()
            }
            Ok(()) = signal_ends.changed() => {
                connection.signal_frames()
            }
            frame = socket.next(), if reading => {
                last_frame = tokio::time::Instant::now();
                let client_frame = matches!(frame, Some(Ok(Message::Text(_) | Message::Binary(_))));
                #[cfg(feature = "test-support")]
                if client_frame {
                    wait_at_frame(&connection.hub).await;
                }
                // The biased select polled the arms of the hub first, and they were pending; an end that came after
                // that poll (a revoke that returned while this frame was read) must still refuse the frame.
                if client_frame
                    && let Some(end) = HubEnd::now(&stop, &generation_closes, connection.dropped.as_deref(), &mut closed, &connection.hub.connections)
                {
                    end.close(&mut socket, &mut connection, commit_buffer).await;
                    break;
                }
                match frame {
                    None | Some(Ok(Message::Close(_))) => break,
                    Some(Err(failure)) => {
                        if frame_too_large(&failure) {
                            tracing::debug!(max = limits.max_frame_bytes, "closing a connection that sent a frame over the limit");
                            // No frame handshake: the WebSocket layer read only the header of the frame over the limit.
                            send_close(&mut socket, &mut connection, CLOSE_FRAME_TOO_LARGE, "frame_too_large").await;
                            // Only a socket with a place of the closing budget drains; another is dropped at once.
                            if connection.close_place.is_some() {
                                drain(&mut socket).await;
                            }
                        }
                        break;
                    }
                    Some(Ok(Message::Text(text))) if busy => connection.on_busy_text(text.as_str()),
                    Some(Ok(Message::Text(text))) => connection.on_text(text.as_str()).await,
                    Some(Ok(Message::Binary(bytes))) if busy => {
                        connection.queued_frames.push_back(QueuedFrame::Binary(bytes));
                        Vec::new()
                    }
                    Some(Ok(Message::Binary(bytes))) => connection.on_binary(bytes).await,
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                }
            }
            Some(commit) = next_commit(&mut connection.commits) => {
                // `Hub::unread_commits` changed.
                connection.hub.slots.changed();
                if busy {
                    connection.queue_commit(commit);
                    Vec::new()
                } else {
                    connection.handle_commit(commit).await
                }
            }
            // After the commits: a ready commit goes out before the answer of a call that wrote it.
            Some(ended) = connection.calls.join_next(), if !connection.calls.is_empty() => {
                connection.call_result(ended)
            }
            // The decision of a function rule: of a `chsub` (its `chready` or its refusal), or of the first `chpub` of a
            // subscription (the publishes that waited for it, or their refusals).
            Some(ended) = connection.channel_rules.join_next(), if !connection.channel_rules.is_empty() => {
                #[cfg(feature = "test-support")]
                wait_at_decision(&connection.hub).await;
                connection.channel_decided(ended)
            }
            // The ping before the channel queue: on a busy channel the queue can be ready at each turn, and a silent client
            // that gets no ping sends no pong, so the idle time would close it. The ping comes once in each interval, so it
            // cannot keep the queue from its turn.
            _ = pings.tick() => {
                let ping = Message::Ping(Default::default());
                if !matches!(tokio::time::timeout(limits.idle_timeout, socket.send(ping)).await, Ok(Ok(()))) {
                    break;
                }
                continue;
            }
            // The channel messages, after the commits (plan ruling 9): a full queue drops its own oldest messages and never
            // waits, so it never slows the commit feed. While a commit waits (queued, or for a feed permit) the queue waits too: a
            // message published after a commit that takes a right goes out only after the recheck of that commit (plan ruling
            // 10). A push meanwhile keeps its wake-up.
            () = connection.channel_queue.ready(), if connection.queued.is_empty() && connection.commit_wait.is_none() => {
                connection.channel_frames()
            }
            // The frames that the rooms send to this connection. The receiver's sender lives in the connection, so the
            // channel never ends.
            Some(frame) = next_room_frame(&connection.hub, &mut connection.yjs.out_rx) => {
                connection.yjs_room_frame(frame);
                Vec::new()
            }
            // A transfer that waited for the transfer budget, or an open that waited for its turn (ruling 85), goes on.
            () = std::future::ready(()), if connection.yjs.can_resume() => connection.yjs_resume().await,
            // A stalled inbound transfer, a chunked `state_reply` with no `chunk_ack` in time, or the end of the second of an
            // awareness frame that waits (spec 12.5), on the hub's clock.
            () = yjs_wait => {
                let now = connection.hub.rooms().now();
                connection.yjs_due(now);
                Vec::new()
            }
            () = tokio::time::sleep_until(deadline), if reading => {
                tracing::debug!(reason, "closing an idle connection");
                close(&mut socket, &mut connection, CLOSE_IDLE, reason).await;
                break;
            }
            }
        };
        if connection.closing {
            break;
        }
        // The channel messages are drained first, then the check of a drop: a message published after a revoke can be in
        // the queue (a channel subscription stays in the hub's table until `release`), and the select may have polled
        // the hub close before the end. After the hub dropped the connection the turn fails closed: only the `error` of
        // an auth refusal with a frame id goes out, before the close; no data that the turn made reaches the client. The
        // feed of a `hello` that joined the hub in this turn is installed before the check, so an end after the join
        // also drops its `ready`. A drop during the send is the filter of `send_all`.
        if let Some(feed) = connection.new_commits.take() {
            connection.commits = Some(feed.commits);
            closed = Some(feed.closed);
            connection.dropped = Some(feed.dropped);
        }
        let outgoing = connection.with_channel_frames_first(outgoing);
        #[cfg(feature = "test-support")]
        wait_at_send(&connection.hub).await;
        let dropped = connection.dropped.as_deref().is_some_and(|dropped| dropped.load(Ordering::SeqCst));
        if dropped
            && let Some(end) =
                HubEnd::now(&stop, &generation_closes, connection.dropped.as_deref(), &mut closed, &connection.hub.connections)
        {
            let outgoing = only_auth_refusals(outgoing);
            // No room frame goes out after the drop: only the auth refusals.
            if send_all(&mut socket, outgoing, Vec::new(), limits.idle_timeout, connection.dropped.as_deref()).await {
                end.close(&mut socket, &mut connection, commit_buffer).await;
            }
            break;
        }
        connection.hub.counters.peak_frames_per_send.fetch_max(outgoing.len(), Ordering::Relaxed);
        let binary = std::mem::take(&mut connection.yjs.pending);
        // The room frames in `binary` count against the frame budget until their send ends (ruling 85).
        let sending = std::mem::take(&mut connection.yjs.sending);
        #[cfg(feature = "test-support")]
        if !binary.is_empty() {
            let probe = &connection.hub.slots.probe;
            wait_at_gate(&connection.hub, &probe.binary_sends, &probe.at_binary_send).await;
        }
        // The send waits while the client does not read; the hub can drop the connection meanwhile. The send goes
        // first: frames that are ready (the `error` of a refused `token` frame whose end closed this connection) go
        // out before the close.
        let sent = tokio::select! {
            biased;
            sent = send_all(&mut socket, outgoing, binary, limits.idle_timeout, connection.dropped.as_deref()) => sent,
            (code, reason) = hub_stopped(&mut stop) => {
                close(&mut socket, &mut connection, code, reason).await;
                break;
            }
            () = generation_closed(&mut generation_closes) => {
                close(&mut socket, &mut connection, GENERATION_CHANGED.code, GENERATION_CHANGED.reason).await;
                break;
            }
            revoke = dropped_by_hub(&mut closed) => {
                close_dropped(&mut socket, &mut connection, revoke, commit_buffer).await;
                break;
            }
        };
        drop(sending);
        if !sent {
            break;
        }
        if let Some((code, reason)) = connection.close_with.take() {
            close(&mut socket, &mut connection, code, reason).await;
            break;
        }
    }
    // The ways out with no close frame: before the socket is dropped, so a client that sees the end of its
    // socket finds its places free. After a close frame `close` released all already.
    connection.release();
    tracing::debug!("connection closed");
    #[cfg(feature = "test-support")]
    task.wait_at_end().await;
    // The place of the closing budget goes back only after the socket is dropped: the budget bounds sockets.
    let close_place = connection.close_place.take();
    drop(socket);
    drop(close_place);
}

/// The state of a connection after a turn that decides whether its channel queue may send in that turn.
#[derive(Clone, Copy, Debug, Default)]
struct ChannelGate {
    /// A commit is queued: the queue waits for it (plan 2d-2, ruling 9), as its own arm of the loop does.
    commits_queued: bool,
    /// A commit waits for a feed permit: a message after it waits for its recheck (plan 2d-2, ruling 10).
    commit_waits: bool,
    /// The connection closes after this turn (`close_with`, for example `session_ended`): the caller lost its session,
    /// so no queued message goes to it.
    closes: bool,
}

/// `outgoing`, with the frames of `channel_frames` before its first `callResult` when `gate` is open. Server code
/// publishes before its function answers: the message is in the queue of the connection before the call ends. When the
/// connection task wakes with both ready, the biased loop takes the call first, and without this the `callResult` would
/// go out before the `chmsg` of its own publish. The queue is drained only for a turn that has a `callResult`, so a turn
/// with no call leaves it to its own arm; the drain takes at most the bound of the queue.
fn channel_frames_before_results(
    mut outgoing: Vec<ServerMessage>,
    gate: ChannelGate,
    channel_frames: impl FnOnce() -> Vec<ServerMessage>,
) -> Vec<ServerMessage> {
    if gate.commits_queued || gate.commit_waits || gate.closes {
        return outgoing;
    }
    let Some(first) = outgoing.iter().position(|frame| matches!(frame, ServerMessage::CallResult { .. })) else {
        return outgoing;
    };
    outgoing.splice(first..first, channel_frames());
    outgoing
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use ferrobase_data::{UserId, test_id};

    use std::sync::atomic::AtomicU64;

    use super::{ChannelGate, Hub, channel_frames_before_results, fallback_random, origin_allowed};
    use crate::channels::{ChannelQueue, Published};
    use crate::limits::{HubConfig, Limits};
    use crate::protocol::ServerMessage;

    /// The CI failure of `a_swap_closes_a_changed_channel_and_keeps_the_same_one`: a call whose function published, and
    /// whose answer is ready at the same turn as the queued `chmsg` of that publish. The `chmsg` goes out first. The
    /// twins: when the queue may not send (a commit is queued or waits, or the connection closes after the turn), the turn
    /// is as it was and the message stays queued; a turn with no `callResult` does not drain the queue.
    #[test]
    fn a_queued_channel_message_goes_before_the_call_result_of_the_same_turn() {
        let queue = ChannelQueue::new(4);
        let published = || std::sync::Arc::new(Published { data: std::sync::Arc::new(serde_json::json!({ "n": 2 })), from: None, at: 7 });
        let result = || ServerMessage::CallResult {
            id: "c1".into(),
            ok: true,
            value: Some(serde_json::json!({ "ok": true })),
            seq: None,
            error: None,
        };
        let kinds = |frames: &[ServerMessage]| -> Vec<String> {
            frames.iter().map(|frame| serde_json::to_value(frame).unwrap()["t"].as_str().unwrap().to_string()).collect()
        };
        queue.push("h1", 1, published());

        let closed = [
            ("a queued commit holds the queue", ChannelGate { commits_queued: true, ..ChannelGate::default() }),
            ("a waiting commit holds the queue", ChannelGate { commit_waits: true, ..ChannelGate::default() }),
            ("a connection that closes gets no queued message", ChannelGate { closes: true, ..ChannelGate::default() }),
        ];
        for (what, gate) in closed {
            let held = channel_frames_before_results(vec![result()], gate, || queue.drain(|_, _| true));
            assert_eq!(kinds(&held), ["callResult"], "{what}");
        }
        let no_call = channel_frames_before_results(Vec::new(), ChannelGate::default(), || queue.drain(|_, _| true));
        assert!(no_call.is_empty(), "a turn with no callResult leaves the queue to its arm");

        let sent = channel_frames_before_results(vec![result()], ChannelGate::default(), || queue.drain(|_, _| true));
        assert_eq!(kinds(&sent), ["chmsg", "callResult"]);
        assert!(queue.drain(|_, _| true).is_empty(), "the message went out one time");
    }

    /// Two hubs each count their own request ids: the first id of each has the count 1.
    #[test]
    fn the_fallback_count_belongs_to_its_counter() {
        let (first, second) = (AtomicU64::new(1), AtomicU64::new(1));
        let (a, b) = (fallback_random(&first), fallback_random(&second));
        assert_eq!(a[2..], 1_u64.to_be_bytes());
        assert_eq!(b[2..], 1_u64.to_be_bytes());
        assert_eq!(fallback_random(&first)[2..], 2_u64.to_be_bytes());
    }

    /// A place of the total limit and one of the user's limit come back on every way out of the task that
    /// holds them: a return, and a panic.
    #[test]
    fn the_counts_return_to_zero_on_a_return_and_on_a_panic() {
        let hub = Hub::with_config(HubConfig {
            limits: Limits { max_connections: 2, max_connections_per_user: 2, ..Limits::default() },
            ..HubConfig::default()
        });
        let alice = UserId::from(test_id("alice"));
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
        let alice = UserId::from(test_id("alice"));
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
