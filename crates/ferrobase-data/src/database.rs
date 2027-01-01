//! The SQLite database: one writer thread and a few reader connections.
mod dry_run;
mod page_read;
mod read_columns;
mod search_read;

pub use page_read::{Page, PageAfter, page_after_range};
pub(crate) use read_columns::{EXPAND_KEY, FieldList, ReadColumns, field_list};
pub use read_columns::{ReadOptionError, ReadShape};

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    num::NonZeroU64,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Sender, SyncSender},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::{
    GuardedOp,
    after_rows::AfterSet,
    aggregate::{AggregateError, AggregateQuery, AggregateSnapshot, MAX_AGGREGATE_BYTES, MAX_GROUPS, group_bytes, json_bytes},
    audit::{ActorKind, AuditActor, AuditEvent, AuditSet},
    authority::{Authority, authorize_delete, authorize_insert, authorize_update, merged_row, visible_to},
    authorizer,
    capture::{Capture, Stored, has_net_change, id_in, load_columns, raw_id, record_changes, table_names, to_changes},
    connection::MAX_STORED_VALUE_BYTES,
    departures::{DEPARTURES_DDL, HORIZONS_DDL, ScopeChanges, Watch, WatchError, WatchSet},
    drain::DrainStep,
    expand::{ExpandError, ExpandLimits, ExpandPlan, ExpandedSnapshot, Link, NodeRows},
    expr::{Expr, ExprError, MAX_NODES},
    guard::{AuthGuard, Denied, OwnerRole, ScopeFlag},
    job_tx::{Touched, replaced_list, reused_ids},
    keys::{KeyError, KeyField},
    names::{CollectionName, PackageName, RowId, UserId},
    offboard::{OffboardParties, OffboardPlan, OffboardReport},
    order::{CheckedOrder, Extent, OrderError, OrderTerm, OrderedSnapshot, Window, WindowEnd, effective_filter},
    package_scope::PackageScope,
    packages::PackageAccess,
    raw_sql::{RawFailure, SqlCommand, SqlRow, SqlScope, SqlValue, TriggerMap, prepare_raw, run_sql_command},
    rule::{ROW_ALIAS, RowRule},
    scalar::{Row, Scalar, User, Value, limit_problem, text_bytes, type_problem, value_problem},
    schema::{Collection, DrainPath, FieldType, OnDelete, Schema, SchemaError, index_name},
    seed::SeedSource,
    server_read::{ByteStop, RowsWithin},
    session::{
        DbError, HookAuthority, HookCall, HookDeadline, HookInput, HookKind, HookLimits, HookReply, HookSession, Limit, OpKind, Operation,
        Origin, TxReply, TxRequest, WriteSource, Written, write_error,
    },
    stamp::{SEQ, StampEnd, Stamped, stamp},
    tx::{Ended, Open, TransactionCommand, TxScope, serve_transaction},
    write_key::{JobWriteKey, PayloadHash, WriteKey, job_write_hash, own_key_hash, payload_hash, place_key},
};

/// The readers that the open makes, by default ([`Readers::open`]).
const READERS: usize = 4;

/// The most idle readers that the pool keeps, by default ([`Readers::max_idle`]). A read when the pool is empty opens
/// one more reader; when it ends and the pool holds this many already, the reader is closed.
const MAX_IDLE_READERS: usize = 8;

/// The sizes of the pool of readers (plan 9-1, ruling 11): an org of a shard has a small one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Readers {
    /// The readers that the open makes (4 by default).
    pub open: usize,
    /// The most idle readers that the pool keeps (8 by default). A read when the pool is empty opens one more reader;
    /// when it ends and the pool holds this many already, the reader is closed.
    pub max_idle: usize,
}

impl Default for Readers {
    fn default() -> Self {
        Readers { open: READERS, max_idle: MAX_IDLE_READERS }
    }
}

/// The most rows of a snapshot (the default of [`RowLimits::snapshot_rows`]): `Database::query` and
/// `Database::query_ordered` refuse a larger result,
/// of any collection, with `QueryError::TooManyRows`. Each takes at most one row more from SQLite, so
/// a large result is never loaded whole. The change feed of a dependent subscription keeps state for each row, which
/// this also bounds. An app that needs more rows pages with an order and a limit.
pub const MAX_SNAPSHOT_ROWS: usize = 10_000;

/// The most ids that `Database::query_ids` binds in one statement.
const ID_CHUNK: usize = 500;

/// The most values that the SQL of a query (the source, the read rule and the filter) may bind; a
/// larger query is refused with `ExprError::FilterTooLarge`. With [`ID_CHUNK`] ids more it stays well
/// below SQLite's limit of 32 766 bound values.
const MAX_QUERY_PARAMS: usize = 20_000;

/// What a query reads, which rows it keeps and their order: `Database::condition`.
#[derive(Clone)]
pub(crate) struct Condition<'a> {
    definition: &'a Collection,
    /// What follows `FROM`, aliased [`ROW_ALIAS`].
    source: String,
    /// The read rule and the filter, over the source.
    sql: String,
    /// The values of the source, then of the condition.
    params: Vec<Scalar>,
    /// How many of `params` are the source's (the first ones).
    source_params: usize,
    /// The `ORDER BY` list: the order terms, then the id.
    order_by: String,
    /// True when the source masks the fields with a read rule (a user's read), so that an order term on
    /// such a field reads its masked column (`Collection::order_column`).
    masked: bool,
    /// The columns that the statement selects: every field ([`ReadColumns::all`]) unless a field list narrows them.
    columns: ReadColumns<'a>,
}

impl<'a> Condition<'a> {
    /// The condition with the columns of a field list (`ReadColumns::of`): the read rule, the filter and the order stay.
    pub(crate) fn with_columns(self, columns: ReadColumns<'a>) -> Condition<'a> {
        Condition { columns, ..self }
    }

    /// The columns that the statement selects, and the keys that a row of the read keeps.
    pub(crate) fn columns(&self) -> &ReadColumns<'a> {
        &self.columns
    }
}

/// The row before a change.
#[derive(Debug, Clone, PartialEq)]
pub enum OldRow {
    /// There was no row: the change is an insert.
    Absent,
    /// The row, with the schema's fields and `_version`.
    Row(Row),
    /// A row was there, but a stored value does not convert to its field's type (the table lacks a
    /// constraint, or raw SQL wrote the value). Only its `id` is known, so a rule or a filter cannot
    /// be evaluated on it.
    Unreadable {
        /// The `id` of the row.
        id: RowId,
    },
}

impl OldRow {
    /// The row, when there was one and it converts.
    #[must_use]
    pub fn row(&self) -> Option<&Row> {
        match self {
            OldRow::Row(row) => Some(row),
            OldRow::Absent | OldRow::Unreadable { .. } => None,
        }
    }
}

/// One row change of a commit, with the row before and after it. A row has one change per commit:
/// the row before the commit's first change of it, and the row after its last change.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// The collection of the row.
    pub collection: CollectionName,
    /// The row before the change.
    pub old: OldRow,
    /// The row after the change, with the schema's fields and `_version`; `None` for a delete, and
    /// when a stored value of the row does not convert (the row then leaves the clients' view).
    pub new: Option<Row>,
    /// True when a record write, or a foreign-key action of one, touched the row in this commit; false when only raw
    /// SQL changed it (spec section 10.4). `beforeCommit` and `after` hooks skip a change that is not `by_record`.
    pub by_record: bool,
}

/// The changes of one write batch, sent to `Options::on_commit` after the transaction commits.
#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    /// The sequence number of the commit. Each commit has the next number.
    pub seq: u64,
    /// The row changes, one per row, in the order of each row's first change. They include the rows
    /// that SQLite's foreign-key actions deleted or nulled.
    pub changes: Vec<Change>,
    /// Where the write of the commit came from: its request, its caller and the depth of its hook chain.
    pub origin: Origin,
    /// How the write or the explicit transaction at depth 0 of the commit ran: the `authority` of its `after` hooks.
    /// `Full` for a raw statement and a system write, which run no rule.
    pub authority: HookAuthority,
}

/// How long a tombstone is kept by default: 7 days. A client that was away longer takes snapshots.
pub const DEFAULT_TOMBSTONE_RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long a write key is kept by default: 7 days. A write sent again after it runs again.
pub const DEFAULT_WRITE_KEY_RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long a `failed` job is kept by default: 7 days (spec 11.1).
pub const DEFAULT_FAILED_JOB_RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);

/// The writer trims tombstones and write keys before a write batch at most once in this time: 1 hour.
pub const TRIM_INTERVAL: Duration = Duration::from_secs(3600);

/// The writer runs `PRAGMA optimize` before a write batch at most once in this time: 24 hours (design 9 of plan
/// user-sql-read). A day with no write needs no new statistics.
pub const OPTIMIZE_INTERVAL: Duration = Duration::from_secs(24 * 3600);

/// The writer checks the statistics after the write that brings the changed rows since its last check to this number
/// (write batches, transactions, raw writes, system writes and offboard writes; not `with_writer` closures). Without
/// it, a table that a large import fills on its first day keeps the plans of a small table until the daily run.
pub const OPTIMIZE_GROWTH_ROWS: usize = 1_000;

/// The time of the writer: for the `at` of tombstones and write keys, for the trim, and for the job runner (plan 2, E1).
pub trait Clock: Send + Sync {
    /// The current time in milliseconds since the Unix epoch. It can go back; the trim stays correct.
    fn now_ms(&self) -> i64;

    /// True when server code reads this clock as `Date` (the shifted clock of `test-server`). The clocks of `serve` and
    /// `dev` give false: `Date` there is the clock of the system.
    fn drives_date(&self) -> bool {
        false
    }

    /// Resolves when the time of this clock is at `at_ms` or later (the `run_at` of the next job; spec 11.3).
    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// The clock of the system.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
            Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
        }
    }

    /// The wait is computed from `now_ms` once; a waiter that wakes early reads the clock again.
    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let rest = u64::try_from(at_ms.saturating_sub(self.now_ms())).unwrap_or(0);
        Box::pin(tokio::time::sleep(Duration::from_millis(rest)))
    }
}

/// A clock of tests (feature `test-support`) that moves only when the test moves it, in milliseconds since the Unix
/// epoch. `advance` ends each `sleep_until` whose time it reaches. The clock counts the `sleep_until` futures that live,
/// so that a test can wait until a limit on this clock is set before it moves the clock ([`TestClock::wait_for_sleepers`]).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone)]
pub struct TestClock(Arc<tokio::sync::watch::Sender<i64>>, Arc<tokio::sync::watch::Sender<usize>>);

#[cfg(any(test, feature = "test-support"))]
impl TestClock {
    /// A clock at `ms`.
    #[must_use]
    pub fn at(ms: i64) -> TestClock {
        TestClock(Arc::new(tokio::sync::watch::Sender::new(ms)), Arc::new(tokio::sync::watch::Sender::new(0)))
    }

    /// Moves the clock forward by `by`, and wakes each waiter whose time is reached.
    ///
    /// # Panics
    ///
    /// When `by` does not fit in an `i64` of milliseconds.
    pub fn advance(&self, by: Duration) {
        let by = i64::try_from(by.as_millis()).expect("a test duration fits an i64 of milliseconds");
        self.0.send_modify(|now| *now += by);
    }

    /// Resolves when at least `count` futures of `sleep_until` of this clock live: each read the time when it was made,
    /// so a move of the clock after this reaches them.
    pub async fn wait_for_sleepers(&self, count: usize) {
        let mut sleepers = self.1.subscribe();
        // The sender lives as long as the clock.
        let _ = sleepers.wait_for(|sleepers| *sleepers >= count).await;
    }

    /// The futures of `sleep_until` of this clock that live now.
    #[must_use]
    pub fn sleepers(&self) -> usize {
        *self.1.borrow()
    }
}

/// One live future of `TestClock::sleep_until`: the drop takes it from the count.
#[cfg(any(test, feature = "test-support"))]
struct Sleeper(Arc<tokio::sync::watch::Sender<usize>>);

#[cfg(any(test, feature = "test-support"))]
impl Sleeper {
    fn new(count: &Arc<tokio::sync::watch::Sender<usize>>) -> Sleeper {
        count.send_modify(|count| *count += 1);
        Sleeper(count.clone())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for Sleeper {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for TestClock {
    fn default() -> Self {
        TestClock::at(0)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        *self.0.borrow()
    }

    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let mut now = self.0.subscribe();
        let sleeper = Sleeper::new(&self.1);
        Box::pin(async move {
            let _sleeper = sleeper;
            // The sender lives as long as the clock; a clock that is gone never reaches the time.
            if now.wait_for(|now| *now >= at_ms).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }
}

/// What `Database::open` runs on the writer thread.
pub struct Options {
    /// Gets each commit on the writer thread, before `Database::write` returns. It must not block:
    /// every write waits for it. A panic in it is logged and does not fail the write.
    pub on_commit: Box<dyn Fn(Arc<Commit>) + Send>,
    /// Gets the new number of each raise (rows changed with no `_seq`: a `with_writer` closure, an operation, a down step,
    /// an uninstall) on the writer thread, before the next command, so before any later commit reaches `on_commit`. A
    /// raise is not a commit. A live feed that holds rows from before the raise must end here: a later commit would move
    /// its number past the new horizon, and the rows that the raise changed (with their old `_seq`) would never come. It
    /// must not block. A panic in it is logged.
    pub on_raise: Box<dyn Fn(u64) + Send>,
    /// Called on the writer thread when a read rule changed with no operation: an install of an audit set whose entries
    /// differ from the old ones (`Database::install_audit`) changes which rows the `_auditTarget` read rule of `audit`
    /// allows. It runs after the new schema is served, so a query after it reads the new rule. A live feed that holds
    /// rows of such a rule must end here, so that its client takes snapshots under the new rule. It must not block. A
    /// panic in it is logged.
    pub on_rules: Box<dyn Fn() + Send>,
    /// How long the trim keeps a tombstone ([`DEFAULT_TOMBSTONE_RETENTION`]).
    pub tombstone_retention: Duration,
    /// How long the trim keeps a write key ([`DEFAULT_WRITE_KEY_RETENTION`]).
    pub write_key_retention: Duration,
    /// How long the trim keeps a `failed` job after its last change ([`DEFAULT_FAILED_JOB_RETENTION`]; spec 11.1).
    pub failed_job_retention: Duration,
    /// The time of the writer ([`SystemClock`]); a test gives its own.
    pub clock: Arc<dyn Clock>,
    /// How a commit waits for the disk ([`Durability::Normal`], the default). A commit survives a crash of the
    /// process; a power loss or a crash of the operating system can lose it (spec section 8.10).
    pub durability: Durability,
    /// The size of the WAL file above which the writer stops the reads that run ([`DEFAULT_WAL_CEILING`]; spec
    /// section 8.10). It is also SQLite's `journal_size_limit`.
    pub wal_ceiling: u64,
    /// The sizes of the pool of readers ([`Readers::default`]: 4 at the open, 8 idle at most).
    pub readers: Readers,
    /// The most rows of a snapshot and the most entries of a delta ([`RowLimits::default`]).
    pub row_limits: RowLimits,
    /// The time limits of the hooks of a session and the hook depth ([`HookLimits::default`]).
    pub hook_limits: HookLimits,
    /// The most bytes of the old and new values of the row changes of one transaction
    /// ([`DEFAULT_MAX_CHANGE_BYTES`], `writes.maxChangeBytes`): text and blob lengths, 8 for a number, 0 for null.
    /// A value counts when the change capture copies it. A value that a row keeps through a change, and through each
    /// later change of the transaction, is copied and counted one time: an update counts the row before it and the
    /// values that it changes. A transaction over it rolls back with `write_too_large`.
    pub max_change_bytes: u64,
    /// The most rows of one step of a drain ([`crate::DEFAULT_DRAIN_CHUNK_ROWS`], `writes.drainChunkRows`; at least 1):
    /// a delete of a row that more rows point to with a relation with `drain: true` is accepted and not run, and each
    /// later step ([`Database::drain_step`]) is one commit that nulls at most this number of rows.
    pub drain_chunk_rows: usize,
    /// True (the default): a thread of the database runs the steps of its drains ([`Database::drain_step`]) until no
    /// delete waits, from the first [`Database::attach_seat_code`] on (a database with no attached code source runs
    /// no step by itself, so that no step skips the hooks of the app). False: only a call of
    /// [`Database::drain_step`] runs a step.
    pub drain_runner: bool,
    /// The timer that measures the hook time of a transaction ([`SystemTimer`]); a test gives its own.
    pub hook_timer: Arc<dyn HookTimer>,
    /// A failure point for tests: it runs before each request of server code on the open transaction, on the
    /// writer's connection. When it gives an error, that error is the result of the request. Only in a build with
    /// the feature `test-support`.
    #[cfg(any(test, feature = "test-support"))]
    pub request_fault: Option<RequestFault>,
    /// Gets the rows that the triggers of the auth crate wrote into its changes table (ruling R-f), in their order, on the
    /// writer thread after the commit that made them: after a write batch, after a system write, after a
    /// [`Database::with_writer`] closure, and at [`Database::guard_auth`] each row that is in the table. The writer
    /// never deletes a row: the auth crate deletes it with its effect (review 15, item 1), so a row that a stop or a
    /// failed effect left is given again at the next open, or at the next write path after
    /// [`Database::user_changes_again`]. It must not block. A panic in it is logged.
    pub on_user_changes: Box<dyn Fn(Vec<UserChange>) + Send>,
    /// The installed packages and the peers of each. A trigger that a record write of a collection of a package fires
    /// cannot read or write the table of a package that the package cannot address (ruling 24 of plan 4a-2). `None`: no
    /// such check (a database with no packages).
    pub packages: Option<Arc<PackageAccess>>,
    /// The seed source of a fresh seed run (plan 4d): the ids of the jobs and files of the writer come from it. Its
    /// clock must be `clock`, else `Database::open` fails with `seed_clock_mismatch`. `None`: random ids.
    pub seed: Option<Arc<SeedSource>>,
    /// The store notice for the rooms: gets the outcome of each Yjs batch of an explicit transaction
    /// (`TxRequest::YjsAppend`) on the writer thread after the transaction committed. `Database::yjs_append` gives its
    /// result to its caller and does not call it. It must not block. A panic in it is logged.
    pub on_yjs_append: crate::yjs::OnYjsAppend,
    /// A failure point for tests: the nth `yjs_append` transaction after `Database::mark_yjs_append_fault` rolls back with
    /// `storage`, one time. Only in a build with the feature `test-support`.
    #[cfg(any(test, feature = "test-support"))]
    pub yjs_append_fault: Option<crate::yjs::YjsAppendFault>,
    /// A hold point for tests: the writer calls it once, in its first `yjs_append` transaction, after the writes and just
    /// before the commit. It can block the writer for as long as it must. Only in a build with the feature
    /// `test-support`.
    #[cfg(any(test, feature = "test-support"))]
    pub yjs_append_hold: Option<Box<dyn FnOnce() + Send>>,
    /// Gets each checkpoint of the checkpoint task (test-support).
    #[cfg(any(test, feature = "test-support"))]
    pub on_checkpoint: Option<crate::checkpoint::OnCheckpoint>,
    /// The checkpoint task waits for one message before each checkpoint (test-support).
    #[cfg(any(test, feature = "test-support"))]
    pub checkpoint_gate: Option<mpsc::Receiver<()>>,
    /// How the writer checkpoints (test-support; the default is the controlled checkpoint of ruling 30).
    #[cfg(any(test, feature = "test-support"))]
    pub checkpoint: crate::checkpoint::CheckpointMode,
    /// The busy wait of the checkpoint connection in ms (test-support); `None`: the store's 5 s.
    #[cfg(any(test, feature = "test-support"))]
    pub checkpoint_busy_timeout_ms: Option<u32>,
    /// The bound in ms of the writer's wait behind a `RESTART` of the checkpoint task (test-support); `None`: the busy
    /// wait of the checkpoint connection. 0: the writer does not wait.
    #[cfg(any(test, feature = "test-support"))]
    pub checkpoint_restart_wait_ms: Option<u32>,
    /// When set, the checkpoint connection gets a busy handler that calls it at its first call for each checkpoint, then
    /// sleeps and retries up to the busy wait of the checkpoint connection (test-support).
    #[cfg(any(test, feature = "test-support"))]
    pub on_checkpoint_busy: Option<Box<dyn Fn() + Send>>,
}

/// One row of the changes table of the auth crate: its number, a user, and the kind of the change (`role`,
/// `disabled`, `superuser_removed`, `deleted`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserChange {
    /// The number of the row (`n`): the auth crate deletes the row by it.
    pub n: i64,
    /// The id of the user.
    pub user: String,
    /// The kind of the change, as the trigger wrote it.
    pub kind: String,
}

/// The mark of a write batch of an impersonation session (part 1c, spec 21): a marked batch writes one row of the
/// guard's marks table (`seq`, `session`, `actor`, `user`, `at`) in its own transaction. Other users see the write as the
/// target's; only these rows tell who wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMark {
    /// The impersonation session.
    pub session: String,
    /// The superuser who acts.
    pub actor: UserId,
    /// The target: the user of the batch.
    pub user: UserId,
}

/// A failure point of `Options::request_fault`: the writer's connection and the request; an error replaces the
/// result of the request.
pub type RequestFault = Box<dyn Fn(&Connection, &TxRequest) -> Option<WriteError> + Send + Sync>;

/// What measures the hook time of a transaction (spec section 8.7): the wall clock of the wall limit for hooks and of
/// the ends of scopes, and the thread CPU clock of a session. The wall ends that a session gets use the real clock,
/// because a session compares them with the real clock.
pub trait HookTimer: Send + Sync {
    /// The current time.
    fn now(&self) -> Instant;

    /// The CPU time of the calling thread on the clock of this timer: only the difference of two reads on the same
    /// thread has a meaning. `None` when the clock cannot be read; then the caller counts wall time (fail closed).
    fn thread_cpu(&self) -> Option<Duration>;

    /// The engine parsed the changes of a `beforeCommit` hook, on the calling thread (tests only): a clock of tests moves
    /// here by the time of that parse.
    #[cfg(any(test, feature = "test-support"))]
    fn input_parsed(&self) {}

    /// True for a clock of tests whose limits are held: a limit comes only when the test moves the clock, never by
    /// real time. Then the end of a deadline that a session and the wait of a transaction get is the end on this
    /// clock, and no wait of the writer or of a session ends by the real clock. The default is false. Only in a build
    /// with the feature `test-support`: read it through [`timer_is_held`].
    #[cfg(any(test, feature = "test-support"))]
    fn held(&self) -> bool {
        false
    }
}

/// [`HookTimer::held`] of `timer`: always false in a build without the feature `test-support`, so that a release build
/// has no branch of a held clock.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn timer_is_held(timer: &dyn HookTimer) -> bool {
    timer.held()
}

/// `HookTimer::held` of `timer`: always false in a build without the feature `test-support`, so that a release build
/// has no branch of a held clock.
#[cfg(not(any(test, feature = "test-support")))]
#[must_use]
#[inline]
pub const fn timer_is_held(_timer: &dyn HookTimer) -> bool {
    false
}

/// A clock of tests (feature `test-support`) whose time does not move: each hook limit, call limit and turn limit on it
/// is held, and never comes (`serve --test-held-limits`).
#[cfg(any(test, feature = "test-support"))]
pub struct FrozenTimer(Instant);

#[cfg(any(test, feature = "test-support"))]
impl FrozenTimer {
    /// A clock that stays at the time of now.
    #[must_use]
    pub fn new() -> FrozenTimer {
        FrozenTimer(Instant::now())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for FrozenTimer {
    fn default() -> Self {
        FrozenTimer::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl HookTimer for FrozenTimer {
    fn now(&self) -> Instant {
        self.0
    }

    /// A constant, so that no CPU limit ends.
    fn thread_cpu(&self) -> Option<Duration> {
        Some(Duration::ZERO)
    }

    fn held(&self) -> bool {
        true
    }
}

/// The real monotonic clock, and the CPU clock of the calling thread.
pub struct SystemTimer;

impl HookTimer for SystemTimer {
    fn now(&self) -> Instant {
        Instant::now()
    }

    /// `clock_gettime(CLOCK_THREAD_CPUTIME_ID)`; `None` when the read fails or the OS has no such clock.
    fn thread_cpu(&self) -> Option<Duration> {
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple", target_os = "freebsd"))]
        {
            nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).ok().map(Duration::from)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple", target_os = "freebsd")))]
        {
            None
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Options {
            hook_limits: HookLimits::default(),
            max_change_bytes: DEFAULT_MAX_CHANGE_BYTES,
            drain_chunk_rows: crate::drain::DEFAULT_DRAIN_CHUNK_ROWS,
            drain_runner: true,
            hook_timer: Arc::new(SystemTimer),
            #[cfg(any(test, feature = "test-support"))]
            request_fault: None,
            on_commit: Box::new(|_| {}),
            on_raise: Box::new(|_| {}),
            on_rules: Box::new(|| {}),
            tombstone_retention: DEFAULT_TOMBSTONE_RETENTION,
            write_key_retention: DEFAULT_WRITE_KEY_RETENTION,
            failed_job_retention: DEFAULT_FAILED_JOB_RETENTION,
            clock: Arc::new(SystemClock),
            durability: Durability::Normal,
            wal_ceiling: DEFAULT_WAL_CEILING,
            readers: Readers::default(),
            row_limits: RowLimits::default(),
            on_user_changes: Box::new(|_| {}),
            packages: None,
            seed: None,
            on_yjs_append: Box::new(|_| {}),
            #[cfg(any(test, feature = "test-support"))]
            yjs_append_fault: None,
            #[cfg(any(test, feature = "test-support"))]
            yjs_append_hold: None,
            #[cfg(any(test, feature = "test-support"))]
            on_checkpoint: None,
            #[cfg(any(test, feature = "test-support"))]
            checkpoint_gate: None,
            #[cfg(any(test, feature = "test-support"))]
            checkpoint: crate::checkpoint::CheckpointMode::Controlled,
            #[cfg(any(test, feature = "test-support"))]
            checkpoint_busy_timeout_ms: None,
            #[cfg(any(test, feature = "test-support"))]
            checkpoint_restart_wait_ms: None,
            #[cfg(any(test, feature = "test-support"))]
            on_checkpoint_busy: None,
        }
    }
}

/// How a commit of the writer waits for the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Durability {
    /// `synchronous = NORMAL`: the server. A crash of the process loses no commit; a power loss can lose the last commits.
    #[default]
    Normal,
    /// `synchronous = OFF`: for tests only, whose commit rate must not depend on the disk.
    Off,
}

/// The default ceiling of the WAL file: 256 MiB.
pub const DEFAULT_WAL_CEILING: u64 = 256 * 1024 * 1024;

/// The default of [`Options::max_change_bytes`]: 256 MiB.
pub const DEFAULT_MAX_CHANGE_BYTES: u64 = 256 * 1024 * 1024;

/// What a trim removed, and the horizon after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimReport {
    /// The number of tombstones removed.
    pub tombstones: usize,
    /// The number of departures removed (plan dav-1b, ruling 17).
    pub departures: usize,
    /// The number of write keys removed.
    pub write_keys: usize,
    /// The horizon after the trim: a reconnect from a lower sequence number takes a snapshot.
    pub horizon: u64,
}

/// What a run of `PRAGMA optimize` did (`Database::optimize_now`): the rows of `sqlite_stat1` before and after it, and its
/// time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OptimizeReport {
    /// The rows of `sqlite_stat1` before the run (0 when the table does not exist).
    pub stat_rows_before: u64,
    /// The rows of `sqlite_stat1` after the run.
    pub stat_rows_after: u64,
    /// The tables whose rows of `sqlite_stat1` or `sqlite_stat4` the run added, changed or removed. A table that the debug pass lists but
    /// whose statistics stay the same (an empty table gets no statistics) is not counted.
    pub tables_analyzed: usize,
    /// The time of the run.
    pub duration: Duration,
}

/// The result of a query.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The rows that the user may read and that match the filter, ordered by `id` byte by byte.
    pub rows: Vec<Row>,
    /// The sequence number of the last commit that the rows include.
    pub seq: u64,
}

/// The most entries (changed rows plus tombstones) that a delta can have (spec section 8; the default of
/// [`RowLimits::delta_entries`]). A larger
/// delta is refused ([`ResumeRefusal::TooLarge`]): the client then takes a snapshot. The query reads at
/// most one entry more than this, so a large delta is never loaded whole.
pub const MAX_DELTA_ENTRIES: usize = 10_000;

/// The row limits of the reads of a database (`Options::row_limits`). The default has the values of the spec,
/// [`MAX_SNAPSHOT_ROWS`] and [`MAX_DELTA_ENTRIES`]; a test server takes small ones, so that its tests reach a limit
/// with a few rows. The sync hub tells them to a client in `ready`, from its own `Limits`: give both the same values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowLimits {
    /// The most rows of a snapshot ([`MAX_SNAPSHOT_ROWS`]).
    pub snapshot_rows: usize,
    /// The most entries of a delta ([`MAX_DELTA_ENTRIES`]).
    pub delta_entries: usize,
}

impl Default for RowLimits {
    fn default() -> Self {
        RowLimits { snapshot_rows: MAX_SNAPSHOT_ROWS, delta_entries: MAX_DELTA_ENTRIES }
    }
}

impl RowLimits {
    /// The limits `snapshot_rows` and `delta_entries`, each from 1 to the limit of the spec ([`MAX_SNAPSHOT_ROWS`],
    /// [`MAX_DELTA_ENTRIES`]); `Database::open` makes the same check of `Options::row_limits`.
    ///
    /// # Errors
    /// [`RowLimitsInvalid`] (`row_limits_invalid`) for 0 or a value above the limit of the spec.
    pub fn new(snapshot_rows: usize, delta_entries: usize) -> Result<RowLimits, RowLimitsInvalid> {
        RowLimits { snapshot_rows, delta_entries }.checked()
    }

    /// The limits when each is from 1 to the limit of the spec.
    fn checked(self) -> Result<RowLimits, RowLimitsInvalid> {
        let good = (1..=MAX_SNAPSHOT_ROWS).contains(&self.snapshot_rows) && (1..=MAX_DELTA_ENTRIES).contains(&self.delta_entries);
        if good { Ok(self) } else { Err(RowLimitsInvalid { snapshot_rows: self.snapshot_rows, delta_entries: self.delta_entries }) }
    }
}

/// A row limit of 0 or above the limit of the spec (final review of 4e, M5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "row_limits_invalid: a snapshot limit and a delta limit are each from 1 to 10000; these are {snapshot_rows} rows and {delta_entries} entries"
)]
pub struct RowLimitsInvalid {
    /// The snapshot limit that was given.
    pub snapshot_rows: usize,
    /// The delta limit that was given.
    pub delta_entries: usize,
}

/// What changed for a subscription after a sequence number N (spec section 8): applied to the rows that
/// the client held at N (upsert `rows`, remove `deletes`), it gives the rows of a snapshot at `seq`.
#[derive(Debug, Clone, PartialEq)]
pub struct Delta {
    /// The rows that changed after N and match now (the read rule, the filter and the window's range),
    /// projected for the user as in a snapshot, in id order.
    pub rows: Vec<Row>,
    /// The ids of the rows that changed after N and do not match now, and of the rows that were deleted
    /// after N, in id order. No id is also in `rows`: a row that was deleted and made again is a row.
    /// An id here can name a row that the user cannot read (spec section 8, "The accepted cost").
    pub deletes: Vec<RowId>,
    /// The sequence number of the last commit that the delta includes.
    pub seq: u64,
    /// The related rows of `rows` (spec section 10.3) for a delta that is read with an expand plan
    /// (`Database::query_delta_expanded`, `Database::query_keys_delta_expanded`): one entry for each node
    /// that is not left out, in plan order. Empty for a delta with no plan.
    pub nodes: Vec<NodeRows>,
}

/// Why the database gives no delta for a `since`: the client must take a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResumeRefusal {
    /// `since` is below the horizon: a tombstone after it can be gone.
    BelowHorizon,
    /// `since` is above the current sequence number: it comes from another or a restored database.
    AboveSeq,
    /// The collection's read rule has `exists`: a row can become visible or hidden with no change of its own.
    Dependent,
    /// The delta has more entries than the delta limit of [`Options::row_limits`] ([`MAX_DELTA_ENTRIES`] by default).
    TooLarge,
    /// The subscription has a search: the feed follows it by query and needs the ids that a snapshot sent (1d spec 10.3).
    Search,
}

impl ResumeRefusal {
    /// A short name of the cause, for logs.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            ResumeRefusal::BelowHorizon => "below_horizon",
            ResumeRefusal::AboveSeq => "above_seq",
            ResumeRefusal::Dependent => "dependent",
            ResumeRefusal::TooLarge => "too_large",
            ResumeRefusal::Search => "search",
        }
    }
}

/// The answer of `Database::query_delta`: a delta, or the reason why there is none.
#[derive(Debug, Clone, PartialEq)]
pub enum Resume {
    /// The rows that changed after `since`.
    Delta(Delta),
    /// No delta: the client must take a snapshot.
    Refused(ResumeRefusal),
}

/// The tombstones of one collection (its address) after a sequence number, at most a number of them; the
/// `(collection, seq)` index serves it.
const TOMBSTONE_STATEMENT: &str = "SELECT id FROM _tombstones WHERE collection = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3";

/// The tombstones of one collection (its address) in the window of a follow, `?2 < seq <= ?3`, in the order of the numbers,
/// at most `?4` of them (ruling 12 of plan mail-1b); the `(collection, seq)` index serves it.
const FOLLOW_TOMBSTONES: &str =
    "SELECT id, seq FROM _tombstones WHERE collection = ?1 AND seq > ?2 AND seq <= ?3 ORDER BY seq, id LIMIT ?4";

/// The most changes of one read of [`Database::follow_read`], when they are of more than one commit. A read never splits
/// one commit: when the limit ends inside the first commit of the window, the read gives each change of that commit.
pub const FOLLOW_LIMIT: usize = 1000;

/// One read of [`Database::follow_read`].
#[derive(Debug, Clone, PartialEq)]
pub struct FollowRead {
    /// The sequence number to which the read is complete: each change of the followed collections with a number at or below
    /// it, and above `after`, is in `changes`. The next read starts after it.
    pub through: u64,
    /// The changes, in the order of (sequence number, collection, id): the collection, the id, the sequence number and the
    /// newest row (`None` when the row was deleted). A row that changed two times in the window is there one time.
    pub changes: Vec<(CollectionName, String, u64, Option<Row>)>,
}

/// Why [`Database::follow_read`] gave no changes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FollowError {
    /// `after` is below the horizon of the database: a tombstone after it can be gone. The follower keeps `horizon`, then
    /// reads its state again from the rows, then follows from `horizon`. A follow from a number above `horizon` can lose
    /// the changes between the two numbers.
    #[error("follow_below_horizon")]
    BelowHorizon {
        /// The horizon of the database.
        horizon: u64,
    },
    /// The followed collections are not the ones of the schema now: an operation added or removed a collection (or one
    /// runs while the read runs). The follower makes a new follow, which takes the collections of the new schema, and
    /// reads its state again from the rows.
    #[error("follow_collections_changed")]
    CollectionsChanged,
    /// The read failed: a SQLite failure.
    #[error("storage")]
    Storage(String),
}

/// Why a query failed.
///
/// It derives `Clone` and `PartialEq` because it crosses a channel and tests compare it, so a
/// storage cause is kept as text, not as a source error.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum QueryError {
    /// The schema has no collection of this name.
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(CollectionName),
    /// The filter does not pass `Collection::check_filter` for the collection and the user.
    #[error("invalid filter: {0}")]
    InvalidExpression(ExprError),
    /// The query has more than `limit` rows (the snapshot limit of [`Options::row_limits`], or a node or
    /// subscription limit); the client must narrow its filter
    /// or page with an order and a limit.
    #[error("the result has more than {limit} rows; a filter or a limit must narrow it")]
    TooManyRows {
        /// The most rows that a query can return.
        limit: usize,
    },
    /// The order, the `limit` or the `until` value does not pass `Collection::check_order`.
    #[error("invalid order: {0}")]
    InvalidOrder(OrderError),
    /// The aggregate request does not pass `Collection::check_aggregate`.
    #[error("invalid aggregate: {0}")]
    InvalidAggregate(AggregateError),
    /// The aggregate has more than `limit` groups (`MAX_GROUPS`); the client must narrow its filter or
    /// its group fields.
    #[error("the aggregate has more than {limit} groups")]
    TooManyGroups {
        /// The most groups of an aggregate.
        limit: usize,
    },
    /// An int `sum` of the aggregate is outside ±`MAX_INT` (2^53 - 1), which a JavaScript number cannot
    /// hold exactly, or SQLite's sum overflowed.
    #[error("the measure \"{measure}\" is outside the safe integer range")]
    AggregateOverflow {
        /// The name (`as`) of the measure.
        measure: String,
    },
    /// The answer of the aggregate (its groups as JSON) is larger than `limit` bytes (`MAX_AGGREGATE_BYTES`). Its
    /// code is `too_many_groups`: the client narrows it as it narrows too many groups.
    #[error("the answer of the aggregate is too large: more than {limit} bytes; narrow it with a filter or fewer group fields")]
    AggregateTooLarge {
        /// The most bytes of an answer.
        limit: usize,
    },
    /// The expand paths do not pass `Schema::expand_plan`, or an expand plan or a back field does not
    /// fit the schema.
    #[error("invalid expand: {0}")]
    InvalidExpand(ExpandError),
    /// The key field of a key read does not pass `Schema::key_field` for the database's schema. Its code
    /// is `invalid_keys`.
    #[error("invalid key: {0}")]
    InvalidKey(KeyError),
    /// The search request does not pass `Collection::checked_search`, or the collection has no search index.
    #[error("invalid search: {0}")]
    InvalidSearch(crate::search::SearchError),
    /// A search passed its budget (spec 8.7). `ops` is the count when the handler stopped it.
    #[error("the search reads too many rows; narrow the search")]
    SearchBudget {
        /// The budget of the answer, in progress-handler operations.
        budget: u64,
        /// The operations counted when the handler stopped the statement.
        ops: u64,
    },
    /// The SQL of a Rust package reached a table or ran a statement that the scope of the package refuses
    /// (`crate::package_scope`). Its code is `package_scope`.
    #[error("{0}")]
    PackageScope(String),
    /// SQLite failed; the text holds the cause.
    #[error("storage error: {0}")]
    Storage(String),
    /// A fault of the server itself (an invariant of a value that only the server makes does not hold).
    /// Its code is `storage`: the client can do nothing about it, and the change feed closes the
    /// connection on it, as on a failure of SQLite.
    #[error("internal error: {0}")]
    Internal(String),
    /// An option of the read (a field list, an expand path with a field list, `maxBytes`) is refused. Its code is
    /// `invalid_request`.
    #[error("invalid read option: {0}")]
    InvalidReadOption(ReadOptionError),
    /// The rows of a find or a get of server code pass its byte bound: `maxBytes`, else the default bound (ruling R9,
    /// owner answers O3 and O6). Its code is `result_too_large`, an answer that is too large, not an input (`too_large` is
    /// a refused input). The message names the bound and never names the row.
    #[error("the rows pass {bound}: the next row has {next_bytes} stored bytes; read fewer fields or rows")]
    ResultTooLarge {
        /// The bound that the rows passed.
        bound: ReadBound,
        /// The stored bytes of the first row that does not fit.
        next_bytes: u64,
    },
    /// The related rows of an expand path of a read of server code pass a bound of the expansion (owner change to ruling
    /// T8-a: no node is left out for its size, and no list is a part of the children). Its code is `result_too_large` for
    /// the byte bound, as the bound of the root rows, and `too_many_rows` for the row bound of a node and of the children
    /// of one row. A subscription leaves such a node out, or marks the parent capped, instead (spec section 10.4).
    #[error("the related rows of the expand path \"{path}\" pass {bound}; expand fewer paths or read fewer rows")]
    ExpandTooLarge {
        /// The expand path of the node that passed the bound.
        path: String,
        /// The bound that it passed.
        bound: ExpandBound,
    },
    /// The writer stopped this read to free the WAL (spec section 8.10, "A stop round"). Its code is `server_busy`:
    /// the caller sends the read again.
    #[error("the server stopped this read; send it again")]
    Stopped,
}

impl QueryError {
    /// The error code that a client sees.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            QueryError::Stopped => "server_busy",
            QueryError::UnknownCollection(_) => "unknown_collection",
            QueryError::InvalidExpression(_) => "invalid_expression",
            QueryError::TooManyRows { .. } => "too_many_rows",
            QueryError::InvalidOrder(_) => "invalid_order",
            QueryError::InvalidAggregate(_) => "invalid_aggregate",
            QueryError::TooManyGroups { .. } | QueryError::AggregateTooLarge { .. } => "too_many_groups",
            QueryError::AggregateOverflow { .. } => "aggregate_overflow",
            QueryError::InvalidExpand(_) => "invalid_expand",
            QueryError::InvalidKey(_) => "invalid_keys",
            QueryError::InvalidSearch(_) => "invalid_search",
            QueryError::SearchBudget { .. } => "too_many_rows",
            QueryError::PackageScope(_) => "package_scope",
            QueryError::InvalidReadOption(_) => "invalid_request",
            QueryError::ResultTooLarge { .. } | QueryError::ExpandTooLarge { bound: ExpandBound::Bytes(_), .. } => "result_too_large",
            QueryError::ExpandTooLarge { bound: ExpandBound::Rows(_) | ExpandBound::Children(_), .. } => "too_many_rows",
            QueryError::Storage(_) | QueryError::Internal(_) => "storage",
        }
    }
}

/// The byte bound of the rows of a read of server code (`QueryError::ResultTooLarge`): the stored bytes of the selected
/// columns of its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadBound {
    /// The `maxBytes` that the caller gave.
    MaxBytes(NonZeroU64),
    /// With no `maxBytes`: the call memory divided by `share` (owner answer O3, ruling T8-a).
    Default {
        /// The bound.
        bytes: NonZeroU64,
        /// The part of the call memory: 4 for a find and a get, 8 for the root rows of a find with `expand`.
        share: u64,
    },
}

impl ReadBound {
    /// The most stored bytes of the rows.
    #[must_use]
    pub fn bytes(self) -> NonZeroU64 {
        match self {
            ReadBound::MaxBytes(bytes) | ReadBound::Default { bytes, .. } => bytes,
        }
    }
}

impl std::fmt::Display for ReadBound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadBound::MaxBytes(bytes) => write!(f, "maxBytes {bytes}"),
            ReadBound::Default { bytes, share } => write!(f, "the default read bound {bytes} (call memory / {share})"),
        }
    }
}

/// The bound of an expansion that a node passed (`QueryError::ExpandTooLarge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpandBound {
    /// The most bytes of the related rows of all paths, as JSON (`ExpandLimits::bytes`).
    Bytes(usize),
    /// The most rows of one node (`ExpandLimits::node_rows`).
    Rows(usize),
    /// The most children of one parent row in a back node (`ExpandLimits::back_relation_rows`).
    Children(usize),
}

impl std::fmt::Display for ExpandBound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExpandBound::Bytes(bytes) => write!(f, "{bytes} bytes as JSON (the related rows of all paths)"),
            ExpandBound::Rows(rows) => write!(f, "{rows} rows"),
            ExpandBound::Children(rows) => write!(f, "{rows} children of one row"),
        }
    }
}

/// A storage error with its cause as text; a statement that SQLite's interrupt stopped is [`QueryError::Stopped`]. Only
/// a stop round of the writer interrupts a statement, and only on a reader (spec section 8.10): the writer
/// connection is never interrupted, and the progress handler of raw SQL has its own path (`raw_sql`).
pub(crate) fn storage(error: impl StorageCause) -> QueryError {
    if error.interrupted() { QueryError::Stopped } else { QueryError::Storage(error.cause()) }
}

/// A cause of a storage error: whether it is the interrupt of a statement, and its text.
pub(crate) trait StorageCause: std::fmt::Display {
    /// Whether SQLite's interrupt stopped the statement.
    fn interrupted(&self) -> bool {
        false
    }

    /// The text of the cause.
    fn cause(&self) -> String {
        self.to_string()
    }
}

impl StorageCause for rusqlite::Error {
    fn interrupted(&self) -> bool {
        self.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted)
    }

    /// SQLite's message with its primary and extended code.
    fn cause(&self) -> String {
        format!("{self}{}", crate::raw_sql::sqlite_codes(self))
    }
}

impl StorageCause for String {}
impl StorageCause for &str {}
impl StorageCause for std::num::TryFromIntError {}
impl<T> StorageCause for std::sync::PoisonError<T> {}

/// One change a client asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Adds a row. It must have every field of the collection.
    Insert {
        /// The collection.
        collection: CollectionName,
        /// The whole row, with its `id`.
        row: Row,
    },
    /// Changes some fields of a row. The `id` cannot change.
    Update {
        /// The collection.
        collection: CollectionName,
        /// The `id` of the row.
        id: RowId,
        /// The fields to change and their new values.
        set: Row,
    },
    /// Removes a row. The `delete` rule is checked for this row only. The relations that point to it
    /// act as SQLite's foreign keys define: a `cascade` row is deleted and a `setNull` field becomes
    /// null, also when the user could not delete or update that row directly, and no hook runs for
    /// them (`before_update` does not run for a set-null update, and there is no delete hook); a
    /// `restrict` row fails the batch with `conflict`. Each of these rows is a change of the same commit,
    /// and a set-null row's `_version` goes up by one.
    Delete {
        /// The collection.
        collection: CollectionName,
        /// The `id` of the row.
        id: RowId,
    },
}

impl Op {
    /// Makes an insert of a row with a text `id` an update of that row with the other values: the create of a job run
    /// again whose row an earlier run made (spec 11.4). Each other op stays as it is.
    pub fn create_as_update(&mut self) {
        let Op::Insert { collection, row } = self else { return };
        let Some(Value::Text(id)) = row.get("id") else { return };
        let id = RowId::from(id.clone());
        let mut set = std::mem::take(row);
        set.remove("id");
        let collection = collection.clone();
        *self = Op::Update { collection, id, set };
    }
}

/// Why a write failed. `code` gives the error code that a client sees.
///
/// It derives `Clone` and `PartialEq` because it crosses the writer thread's channel and tests
/// compare it, so a storage cause is kept as text, not as a source error.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum WriteError {
    /// The schema has no collection of this name.
    #[error("unknown collection \"{0}\"")]
    UnknownCollection(CollectionName),
    /// The collection's rule for this kind of write is missing or false for the row.
    #[error("the {op} rule of collection \"{collection}\" denies this write")]
    RuleDenied {
        /// The collection.
        collection: CollectionName,
        /// The rule: `create`, `update` or `delete`.
        op: &'static str,
    },
    /// The write rule of a field denies this write: the write changes the field, and the rule is false
    /// for the user. The message names the field and no value. Its code is `rule_denied`.
    #[error("collection \"{collection}\": the field \"{field}\" cannot be written by this user")]
    FieldDenied {
        /// The collection.
        collection: CollectionName,
        /// The field.
        field: String,
    },
    /// A field is unknown, missing or of the wrong type, or a constraint of the table failed.
    #[error("collection \"{collection}\": {message}")]
    InvalidRow {
        /// The collection.
        collection: CollectionName,
        /// What is wrong with the row.
        message: String,
        /// The field at fault, when one field is.
        field: Option<String>,
    },
    /// The row is above the store limit ([`MAX_STORED_VALUE_BYTES`]). Its code is `row_too_large`.
    #[error("collection \"{collection}\": the row is larger than the store limit of {limit} bytes", limit = MAX_STORED_VALUE_BYTES)]
    RowTooLarge {
        /// The collection.
        collection: CollectionName,
        /// The largest field of the row; `None` when SQLite refused the row and no field is known.
        field: Option<String>,
    },
    /// The answer that the key of a job write stores is above the store limit. Its code is `answer_too_large`.
    #[error("the answer of the job write is larger than the store limit of {limit} bytes", limit = MAX_STORED_VALUE_BYTES)]
    AnswerTooLarge,
    /// A guard, a `before` hook or a `beforeCommit` hook threw `reject(code, message, { field })`. Its code is
    /// `rejected`; `reason` is the app's code, and the message is the app's.
    #[error("{message}")]
    Rejected {
        /// The app's code.
        reason: String,
        /// The app's message.
        message: String,
        /// The field at fault, when one is.
        field: Option<String>,
    },
    /// A hook let a forbidden error (`authorize`, a write of `db.as(user)`) go uncaught. Its code is `rule_denied`.
    #[error("this write is not permitted")]
    Forbidden,
    /// Server code failed: a throw, a wrong return value, the memory limit, a depth above the limit, a panic.
    /// Its code is `server_error`. The text is the detail for the log; the client gets the fixed message.
    #[error("the server could not do this write")]
    ServerError(String),
    /// A hook limit ended. Its code is `hook_timeout`.
    #[error("the server could not do this {op} in time")]
    HookTimeout {
        /// The limit that ended first.
        limit: Limit,
        /// What the limit ended.
        op: OpKind,
    },
    /// No runtime was free in time. Its code is `server_busy`.
    #[error("the server is busy; send the write again")]
    Busy,
    /// No row has this `id`.
    #[error("collection \"{collection}\": no row with id \"{id}\"")]
    NotFound {
        /// The collection.
        collection: CollectionName,
        /// The `id` that was not found.
        id: RowId,
    },
    /// The row cannot be deleted: a relation with `onDelete` restrict points to it. Its code is `conflict`.
    #[error("collection \"{collection}\": the row with id \"{id}\" cannot be deleted: a relation with onDelete restrict points to it")]
    Referenced {
        /// The collection.
        collection: CollectionName,
        /// The `id` of the row.
        id: RowId,
    },
    /// The row has a `_version` other than the one that the caller read ([`Database::write_checked`]). Its code is `stale`.
    #[error("the row changed after it was read")]
    Stale {
        /// The collection.
        collection: CollectionName,
        /// The `id` of the row.
        id: RowId,
    },
    /// A row that a guard of a user's write read changed after the guards and before the writer reached the write
    /// ([`crate::Decided`]): nothing ran. It is not stored with the write key: the caller runs the guards again on the
    /// new state and sends the write again ([`crate::with_guard_retries`]). Its code is `write_conflict`.
    #[error("a row that a guard read changed before the write; send it again")]
    WriteConflict {
        /// The collection.
        collection: CollectionName,
        /// The `id` of the row.
        id: RowId,
    },
    /// A row with this `id` exists already.
    #[error("collection \"{collection}\": a row with id \"{id}\" exists already")]
    Conflict {
        /// The collection.
        collection: CollectionName,
        /// The `id` that is taken.
        id: RowId,
    },
    /// Another row holds the value of a unique index that the write sets. Its code is `conflict`. The message names
    /// the fields of the index and no row: the write's own row is not the one that "exists", and the row that holds
    /// the value can be one that the user cannot read.
    /// For an index on one field, `field()` is that field (a form puts the error on it); for an index on several
    /// fields there is no one field at fault: `field()` is `None`, and the message lists the fields.
    #[error("collection \"{collection}\": another row holds this value of the unique fields {}", .fields.join(", "))]
    Taken {
        /// The collection.
        collection: CollectionName,
        /// The fields of the unique index, in index order; never empty.
        fields: Vec<String>,
    },
    /// A trigger that a record write fired reached the table of a package that the package of the written collection cannot
    /// address (ruling 24 of plan 4a-2). The text names the table and the packages.
    #[error("{0}")]
    NotAPeer(String),
    /// The SQL of a Rust package reached a table or ran a statement that the scope of the package refuses
    /// (`crate::package_scope`). Its code is `package_scope`.
    #[error("{0}")]
    PackageScope(String),
    /// [`Database::seed_put`] refused the write of a seed of a Rust package: `seed_row_not_seeded` (the row exists and
    /// (package, env) does not own it), `collection_not_a_peer`, or `unknown_collection` for an address that does not parse.
    /// The text never holds a value of a row.
    #[error("{message}")]
    SeedPut {
        /// The stable code.
        code: &'static str,
        /// What is wrong.
        message: String,
    },
    /// SQLite failed, or the writer thread stopped; the text holds the cause.
    #[error("storage error: {0}")]
    Storage(String),
    /// The write key was used before by this user with another payload. The message names no payload.
    #[error("this write key was used before with another payload")]
    KeyReused,
    /// A refusal that this write key got before, read back from `_writes`: the batch did not run again.
    #[error("{message}")]
    Stored {
        /// The code that the first refusal had.
        code: &'static str,
        /// The message that the first refusal had.
        message: String,
        /// The field that the first refusal had.
        field: Option<String>,
        /// The app's code that the first refusal had (`rejected`).
        reason: Option<String>,
    },
    /// The app is in read-only mode (plan 9-1, ruling 14): the writer did not run the write. It is not stored with the
    /// write key, so the same write can go again after the mode ends. Its code is `read_only`.
    #[error("{}", crate::read_only::READ_ONLY_MESSAGE)]
    ReadOnly,
    /// An offboard step of a user delete ([`Database::offboard_write`]) refused or failed: the delete rolled back. Its code
    /// is `offboard_refused` with the package's code and message, else `offboard_failed`. The text never holds the cause
    /// of a failure: the log has it. A step whose write went over `writes.maxChangeBytes` is not this error but
    /// [`WriteError::TooLarge`] (ruling 26, G226).
    #[error("{}", offboard_text(package, refusal.as_ref()))]
    Offboard {
        /// The package of the step.
        package: PackageName,
        /// The package's code and message of a refusal; `None` for a failure.
        refusal: Option<(String, String)>,
    },
    /// The core reassign of a user delete would give the new owner a value of a unique index that another row holds
    /// (ruling C3). Its code is `conflict`; the fields are the detail of the error.
    #[error("the user delete cannot reassign {field}: another row holds this value of the unique index {index}")]
    ReassignConflict {
        /// The declared field, `<collection>.<field>`.
        field: String,
        /// The SQL name of the unique index.
        index: String,
        /// The package that owns the field (`app` for an extra field of `users`).
        package: String,
    },
    /// Server code named an actor (`Origin::actor`) that is not an enabled, not-deleted user: `users` has no row with the
    /// id, or the row is disabled or deleted. The whole write rolls back. Its code is `unknown_actor`; the text is the id.
    #[error("the actor \"{0}\" of this write is not an enabled, not-deleted user")]
    UnknownActor(String),
    /// A write of the core collection `audit` by anything but the core (design 4.4): a client, a record write of server
    /// code with full authority, raw SQL, the SQL of a package, or a trigger. The whole write rolls back. Its code is
    /// `audit_read_only`.
    #[error("{}", crate::audit::READ_ONLY_MESSAGE)]
    AuditReadOnly,
    /// An event of a package (`db.audit.event`, `PackageData::audit_event`) was refused: a bad kind, detail, collection or
    /// record, or more events than one commit holds. Nothing of it is written. Its code is `audit_event`; the text is the
    /// reason.
    #[error("audit_event: {0}")]
    AuditEvent(String),
    /// A seat hook of the app refused the seat that the write gives a `users` row (`crate::seat`). Its code is
    /// `seat_refused`; the message is the app's, capped as a stored refusal. The app's code goes to the log only.
    #[error("{message}")]
    SeatRefused {
        /// The app's message.
        message: String,
    },
    /// The seat rule of the app could not be checked: no free runtime, a throw, the memory limit, the deadline, a
    /// failed count. The write is refused (fail closed). Its code is `seat_check_failed`.
    #[error("the seat rule of the app could not be checked; the write is refused")]
    SeatCheckFailed,
    /// The old and new values of the row changes of the transaction are over `writes.maxChangeBytes`
    /// ([`Options::max_change_bytes`]); nothing of it is written. `bytes` is the count when the writer stopped, so the
    /// whole write can be larger. Its code is `write_too_large`.
    #[error(
        "the old and new values of the rows that this transaction changes have {bytes} bytes, more than \
         writes.maxChangeBytes ({cap}); nothing is written"
    )]
    TooLarge {
        /// The counted bytes.
        bytes: u64,
        /// The cap.
        cap: u64,
    },
}

/// The text of [`WriteError::Offboard`].
fn offboard_text(package: &PackageName, refusal: Option<&(String, String)>) -> String {
    match refusal {
        Some((_, message)) => format!("the package {package} refused the user delete: {message}"),
        None => format!("the offboard of the package {package} failed; the user delete did not run"),
    }
}

impl WriteError {
    /// The error code that a client sees.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            WriteError::UnknownCollection(_) => "unknown_collection",
            WriteError::RuleDenied { .. } | WriteError::FieldDenied { .. } | WriteError::Forbidden => "rule_denied",
            WriteError::InvalidRow { .. } => "invalid_row",
            WriteError::RowTooLarge { .. } => "row_too_large",
            WriteError::AnswerTooLarge => "answer_too_large",
            WriteError::Rejected { .. } => "rejected",
            WriteError::ServerError(_) => "server_error",
            WriteError::HookTimeout { .. } => "hook_timeout",
            WriteError::Busy => "server_busy",
            WriteError::NotFound { .. } => "not_found",
            WriteError::Stale { .. } => "stale",
            WriteError::WriteConflict { .. } => "write_conflict",
            WriteError::Conflict { .. }
            | WriteError::Referenced { .. }
            | WriteError::Taken { .. }
            | WriteError::ReassignConflict { .. } => "conflict",
            WriteError::NotAPeer(_) => "sql_not_a_peer",
            WriteError::PackageScope(_) => "package_scope",
            WriteError::SeedPut { code, .. } => code,
            WriteError::Storage(_) => "storage",
            WriteError::KeyReused => "key_reused",
            WriteError::Stored { code, .. } => code,
            WriteError::ReadOnly => "read_only",
            WriteError::Offboard { refusal: Some(_), .. } => "offboard_refused",
            WriteError::Offboard { refusal: None, .. } => "offboard_failed",
            WriteError::UnknownActor(_) => "unknown_actor",
            WriteError::AuditReadOnly => crate::audit::AUDIT_READ_ONLY,
            WriteError::AuditEvent(_) => crate::audit::AUDIT_EVENT,
            WriteError::SeatRefused { .. } => "seat_refused",
            WriteError::SeatCheckFailed => "seat_check_failed",
            WriteError::TooLarge { .. } => "write_too_large",
        }
    }

    /// The field at fault, when one field is: of `invalid_row`, `row_too_large`, `rejected`, a stored refusal, and
    /// `Taken` of an index on one field.
    #[must_use]
    pub fn field(&self) -> Option<&str> {
        match self {
            WriteError::InvalidRow { field, .. }
            | WriteError::RowTooLarge { field, .. }
            | WriteError::Rejected { field, .. }
            | WriteError::Stored { field, .. } => field.as_deref(),
            WriteError::Taken { fields, .. } if fields.len() == 1 => fields.first().map(String::as_str),
            _ => None,
        }
    }

    /// The app's code of a rejection (`rejected`, and a stored `rejected`), the package's code of `offboard_refused`, and
    /// the name of the limit of `hook_timeout` (`Limit::as_str`, the names of the `error` event).
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            WriteError::Rejected { reason, .. } => Some(reason),
            WriteError::HookTimeout { limit, .. } => Some(limit.as_str()),
            WriteError::Offboard { refusal: Some((code, _)), .. } => Some(code),
            WriteError::Stored { reason, .. } => reason.as_deref(),
            _ => None,
        }
    }

    /// Whether the refusal is a decision about this payload, which a retry would get again: the
    /// writer stores it with the write key. `storage`, `server_error`, `hook_timeout`, `server_busy`, `read_only`,
    /// `write_conflict` (the guards run again on the new state) and `unknown_actor` (the user can be enabled) and
    /// `seat_check_failed` can pass on a retry, as `write_too_large` can after the operator raises the cap, and
    /// `key_reused` and a stored answer are not new refusals, so none of them is stored. `seat_refused` is the app's
    /// decision, as `rejected`
    /// is: it is stored, and a hook's write that gets it can catch it. An offboard error is not a decision about a
    /// payload: a package can decide otherwise on a retry.
    pub(crate) fn is_decided(&self) -> bool {
        !matches!(
            self,
            WriteError::Storage(_)
                | WriteError::ServerError(_)
                | WriteError::HookTimeout { .. }
                | WriteError::Busy
                | WriteError::ReadOnly
                | WriteError::WriteConflict { .. }
                | WriteError::UnknownActor(_)
                | WriteError::KeyReused
                | WriteError::Stored { .. }
                | WriteError::Offboard { .. }
                | WriteError::SeatCheckFailed
                | WriteError::TooLarge { .. }
        )
    }
}

/// The most bytes of the message of a stored refusal and of an app's rejection: 8 KiB, the size that spec section 13
/// gives a stored job error.
pub(crate) const MAX_STORED_MESSAGE: usize = 8 * 1024;

/// The most bytes of the `reason` (an app's code) and the `field` (a field name) of a stored refusal and of an app's
/// rejection.
pub(crate) const MAX_STORED_NAME: usize = 256;

/// `text` cut to at most `max` bytes, at a character boundary.
pub(crate) fn capped(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let end = (0..=max).rev().find(|index| text.is_char_boundary(*index)).unwrap_or(0);
    &text[..end]
}

/// The codes that the writer stores (see `WriteError::is_decided`), to read a stored code back as a
/// `&'static str`.
const STORED_CODES: [&str; 11] = [
    "rule_denied",
    "invalid_row",
    "row_too_large",
    "answer_too_large",
    "rejected",
    "not_found",
    "conflict",
    "unknown_collection",
    "stale",
    crate::audit::AUDIT_READ_ONLY,
    "seat_refused",
];

/// Why `Database::open` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OpenError {
    /// The schema did not pass `Schema::validate`.
    #[error(transparent)]
    Schema(#[from] SchemaError),
    /// The data directory cannot be made.
    #[error("cannot create the data directory {}", path.display())]
    CreateDir {
        /// The data directory.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The database file cannot be opened.
    #[error("cannot open {}", path.display())]
    Open {
        /// The database file.
        path: PathBuf,
        /// The cause.
        source: rusqlite::Error,
    },
    /// The pragmas or the bookkeeping tables cannot be set up.
    #[error("cannot set up {}", path.display())]
    Setup {
        /// The database file.
        path: PathBuf,
        /// The cause.
        source: rusqlite::Error,
    },
    /// The data directory was made by an older binary: a table of the server has an older shape (for example
    /// `_tombstones` with no `version` column). There is no upgrade path; the cure is a new data directory.
    #[error(
        "{} was made by an older version of ferrobase: the table {table} has no column \"{column}\"; there is no upgrade path, so start with a new data directory",
        path.display()
    )]
    OldDataDirectory {
        /// The database file.
        path: PathBuf,
        /// The table of the server with the old shape.
        table: &'static str,
        /// The column that it does not have.
        column: &'static str,
    },
    /// A restore was cut in the middle of its switch (the marker of [`crate::restore_marker`]): the database may be
    /// missing or old, and an open would make an empty one.
    #[error(
        "a restore of the set {set} was cut in the middle of its switch, so the database may be missing or old: run `{}` again to finish it (the marker is <data>/restore/switching)",
        crate::restore_marker::rerun_command(set, *replace, *pre_migration)
    )]
    RestoreCut {
        /// The set that the cut restore was putting in place.
        set: String,
        /// Whether the cut restore had `--replace`.
        replace: bool,
        /// Whether the cut restore had `--from pre-migration`.
        pre_migration: bool,
    },
    /// `Options::seed` is set and `Options::clock` is not the clock of that seed.
    #[error("seed_clock_mismatch: the clock of the database is not the clock of its seed source")]
    SeedClockMismatch,
    /// `Options::row_limits` has a limit of 0 or above the limit of the spec.
    #[error(transparent)]
    RowLimits(#[from] RowLimitsInvalid),
    /// The OS gave no random bytes for the database id.
    #[error("cannot make a database id")]
    Random(#[source] getrandom::Error),
    /// A reader connection cannot be opened.
    #[error("cannot open a reader on {}", path.display())]
    Reader {
        /// The database file.
        path: PathBuf,
        /// The cause.
        source: rusqlite::Error,
    },
    /// The columns of the existing tables cannot be read.
    #[error("cannot read the table columns")]
    Columns(#[source] rusqlite::Error),
    /// The OS refused a new thread.
    #[error("cannot start the writer thread")]
    Spawn(#[source] std::io::Error),
    /// The writer thread ended before it reported that it was ready.
    #[error("the writer thread stopped before it was ready")]
    WriterStopped,
}

/// Why `Database::with_writer` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WriterError {
    /// The writer thread has stopped.
    #[error("the writer thread has stopped")]
    Stopped,
    /// The closure panicked; the text is the panic message. The writer keeps running.
    #[error("the closure on the writer thread panicked: {0}")]
    Panicked(String),
    /// The columns cannot be read after the closure, so change events could not be mapped.
    #[error("cannot read the table columns after the closure")]
    Columns(#[source] rusqlite::Error),
    /// A statement of the writer (the horizon, the trim) failed.
    #[error("a statement on the writer connection failed")]
    Storage(#[source] rusqlite::Error),
    /// [`Database::guard_auth`] got a guard that it cannot take.
    #[error("{0}")]
    Guard(String),
    /// A call of the writer from the writer thread itself (a closure, a hook, a callback): it would wait for an answer
    /// that only it can give.
    #[error("the database writer was called from the writer thread; the call would wait for itself")]
    OnWriterThread,
    /// The app is in read-only mode (plan 9-1, ruling 14): the writer did not run the closure.
    #[error("the app is read-only now; the writer did not run the closure")]
    ReadOnly,
    /// The sequence number of the last commit cannot be read ([`Database::enter_read_only`]).
    #[error("the sequence number cannot be read: {0}")]
    Seq(#[source] QueryError),
    /// The hooks of the read-only mode did not end in the limit of the enter ([`Database::enter_read_only_within`]): the
    /// enter undid its hold.
    #[error("the hooks of the read-only mode did not end in their limit")]
    HooksLimit,
}

/// What the database serves after an operation commits ([`Database::operation`]): the schema and the record layer of
/// the packages.
pub struct NextGeneration {
    /// The schema of the set after the operation.
    pub schema: Schema,
    /// The installed packages and their peers after the operation (`Options::packages`).
    pub access: Option<Arc<PackageAccess>>,
}

/// The failure of an operation ([`Database::operation`]): the error of its work, or the error of the writer.
#[derive(Debug, thiserror::Error)]
pub enum OperationError {
    /// The work gave this error: nothing was installed and the swap did not run.
    #[error("{0}")]
    Work(String),
    /// The writer failed before, during or after the work (see [`Database::operation`]).
    #[error(transparent)]
    Writer(#[from] WriterError),
}

/// The schema and the record layer of the packages, as one value: they change together.
type Generation = (Arc<Schema>, Option<Arc<PackageAccess>>);

/// What the database serves now: the schema and the record layer of the packages, behind one lock, so that no reader
/// sees the schema of one operation with the access of another. The writer thread replaces both after an operation and
/// before its next command ([`Database::operation`]); a reader takes the value once for each call.
struct Served {
    current: RwLock<Generation>,
    /// The number of the generation of the writer: 0 at the open, one more at each operation that installed its next
    /// generation (I1 of the review of Task 12 of plan 4c). A sync write carries the number under which the hub decided
    /// its guards; the writer refuses one of an older number.
    stamp: std::sync::atomic::AtomicU64,
}

impl Served {
    fn snapshot(&self) -> Generation {
        self.current.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn install(&self, generation: Generation) {
        *self.current.write().unwrap_or_else(std::sync::PoisonError::into_inner) = generation;
    }
}

/// How the writer thread ended (`Database::wait_for_writer_end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriterEnd {
    /// An orderly stop (`Database::close`, the drop of the database), or the end of its commands.
    Closed,
    /// The writer died: a panic, or a state of its connection that it cannot serve on (a transaction that stays open,
    /// a connection that cannot be restored). The database takes no more writes; its owner stops the server, so that
    /// its supervisor starts it again (part 1 fixes, M3).
    Died,
}

/// The answer of `Database::install_audit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditInstall {
    /// The writer serves the new set: each later batch reads it.
    Installed,
    /// The writer has the set of a newer generation; that set stays.
    Stale,
    /// The writer had stopped in order (the stop of the server): no batch reads a set any more, so nothing is lost.
    Stopped,
}

/// The end of the writer thread, for `Database::wait_for_writer_end`.
#[derive(Default)]
struct WriterLife {
    end: Mutex<Option<WriterEnd>>,
    changed: std::sync::Condvar,
}

impl WriterLife {
    fn set(&self, end: WriterEnd) {
        *self.end.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(end);
        self.changed.notify_all();
    }

    /// The end of the writer thread, when it ended.
    fn ended(&self) -> Option<WriterEnd> {
        *self.end.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wait(&self) -> WriterEnd {
        let mut end = self.end.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(end) = *end {
                return end;
            }
            end = self.changed.wait(end).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// A watch on the end of the writer thread that does not own the database. A wait that holds the `Database` itself
/// keeps its orderly stop from running when the owner unwinds (a panic): the mark of an open database stays, and the
/// next start gives the database a new id (spec 8.10).
#[derive(Clone)]
pub struct WriterWatch(Arc<WriterLife>);

impl WriterWatch {
    /// Blocks until the writer thread ends, as [`Database::wait_for_writer_end`] does.
    pub fn wait(&self) -> WriterEnd {
        self.0.wait()
    }
}

/// The error of a write that reaches a writer that has stopped: `server_busy`, so that the client sends it again
/// (a write key makes that safe). The writer stops at an orderly stop of the server (SIGTERM), and when it dies, after
/// which the server stops; either way a new start takes the write (part 1 fixes, M4).
fn writer_gone() -> WriteError {
    WriteError::Busy
}

/// Why [`Database::shutdown`] failed: the writer thread had died (a panic, or a connection that it could not serve on,
/// [`WriterEnd::Died`]). A commit that it ran is still on disk; the database is closed all the same.
#[derive(Debug, thiserror::Error)]
#[error("the writer thread of the database panicked")]
pub struct WriterPanicked;

/// The error and each of its sources, joined with ": ", for an error that keeps its cause as text.
fn chain_text(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// A database error of the SQL of a [`Database::system_write`] closure: `storage`, with the message of the auth guard
/// when the guard refused the statement.
impl From<rusqlite::Error> for WriteError {
    fn from(error: rusqlite::Error) -> WriteError {
        match crate::guard::explain(error) {
            // A statement of an `also` step, or one that a trigger runs, that wrote the audit log (design 4.4).
            rusqlite::Error::SqliteFailure(_, Some(message)) if crate::audit::is_read_only_refusal(&message) => WriteError::AuditReadOnly,
            other => write_storage(other),
        }
    }
}

pub(crate) fn write_storage(error: impl std::fmt::Display) -> WriteError {
    WriteError::Storage(error.to_string())
}

fn unknown<'a>(schema: &'a Schema, collection: &CollectionName) -> Result<&'a Collection, WriteError> {
    schema.collections.get(collection).ok_or_else(|| WriteError::UnknownCollection(collection.clone()))
}

/// The text of a panic's payload, for the log.
pub(crate) fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// Whether `rule` allows `row` for `user`. A pure rule is evaluated in memory and runs no query. A rule
/// with `exists` runs one `SELECT` on `conn` (the write's transaction), with the row's fields as bound
/// values (`RowRule::to_candidate_sql`): its `exists` read the tables as the batch has left them so far,
/// with the batch's earlier ops applied and this op not yet. With `exclude`, an `exists` on the rule's own
/// collection leaves out the row with that id (the update checks). A SQLite failure is `storage`.
pub(crate) fn rule_passes(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    rule: &RowRule,
    user: &User,
    row: &Row,
    exclude: Option<&RowId>,
) -> Result<bool, WriteError> {
    match rule {
        RowRule::Pure(expr) => Ok(expr.eval(row, user)),
        RowRule::WithExists(_) => {
            let (condition, params) = rule.to_candidate_sql(schema, collection, user, row, exclude);
            // The text depends only on the rule, so the cached statement serves each check of it.
            let value: Option<i64> = conn
                .prepare_cached(&format!("SELECT {condition}"))
                .and_then(|mut statement| statement.query_row(rusqlite::params_from_iter(params.iter()), |r| r.get(0)))
                .map_err(write_storage)?;
            match value {
                Some(1) => Ok(true),
                // 0 is false and NULL is unknown: both are "not true", so the rule denies.
                Some(0) | None => Ok(false),
                Some(other) => Err(WriteError::Storage(format!("a rule condition gave {other}, not 0, 1 or NULL"))),
            }
        }
    }
}

/// A missing rule denies; else the rule must pass for `row` (`rule_passes`, with `exclude`).
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the check; a struct would only rename them")]
pub(crate) fn allow(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    op: &'static str,
    rule: Option<&RowRule>,
    row: &Row,
    user: &User,
    exclude: Option<&RowId>,
) -> Result<(), WriteError> {
    match rule {
        Some(rule) if rule_passes(conn, schema, collection, rule, user, row, exclude)? => Ok(()),
        Some(_) | None => Err(WriteError::RuleDenied { collection: collection.clone(), op }),
    }
}

/// The write rule of `field` in `spec`, when the field has one.
fn write_rule<'a>(spec: &'a Collection, field: &str) -> Option<&'a Expr> {
    spec.fields.get(field).and_then(|field| field.write.as_ref())
}

/// Checks the write rule of each field in `changed` (in name order) on `judged` for `user`: the stored
/// row for an update, the new row for an insert. The first rule that is false denies the write with
/// `WriteError::FieldDenied`, which names the field and no value. A pure condition: no query runs.
pub(crate) fn check_field_writes<'a>(
    collection: &CollectionName,
    spec: &Collection,
    changed: impl IntoIterator<Item = &'a str>,
    judged: &Row,
    user: &User,
) -> Result<(), WriteError> {
    for field in changed {
        if write_rule(spec, field).is_some_and(|rule| !rule.eval(judged, user)) {
            tracing::debug!(collection = %collection, field, "a field write rule denies a write");
            return Err(WriteError::FieldDenied { collection: collection.clone(), field: field.to_string() });
        }
    }
    Ok(())
}

/// The fields of `set` (normalized) whose write rule an update must check, in name order: each field
/// with a write rule whose value in `set` differs from the stored value (`same_value`).
///
/// The comparison with the stored value is an answer about that value, so it is made only for a value
/// that `user` can read. The row `old` is one that `user` can read: for a row that the user cannot read the
/// write stops before this step with `not_found` (`visible_to`). For each field that `user` cannot read in
/// the row (`visible_fields`), the field is checked whatever its value: else "the stored value passes,
/// another value is denied" would tell a user the value of a hidden field.
pub(crate) fn update_changes<'a>(spec: &Collection, set: &'a Row, old: &Row, user: &User) -> Vec<&'a str> {
    let protected: Vec<(&'a str, &'a Value)> =
        set.iter().filter(|(name, _)| write_rule(spec, name).is_some()).map(|(name, value)| (name.as_str(), value)).collect();
    if protected.is_empty() {
        return Vec::new();
    }
    let visible = spec.visible_fields(old, user);
    protected
        .into_iter()
        .filter(|(name, value)| !visible.contains(name) || !old.get(*name).is_some_and(|stored| same_value(stored, value)))
        .map(|(name, _)| name)
        .collect()
}

/// Whether two normalized values are the same for a field write rule: `Value` equality (an integer sent
/// for a real field is normalized to the same real), except that two `json` values compare by value
/// (`same_json`), so that a row that a JavaScript client read and sends back unchanged is unchanged. A stored json value is
/// parsed for the compare; `Value`'s `==` would compare its numbers by their text. A text that does not parse is the same
/// as nothing.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Json(a), Value::Json(b)) => same_json(a, b),
        (Value::StoredJson(a), Value::StoredJson(b)) if a.text() == b.text() => true,
        (Value::StoredJson(_) | Value::Json(_), Value::StoredJson(_) | Value::Json(_)) => {
            json_of(a).zip(json_of(b)).is_some_and(|(a, b)| same_json(&a, &b))
        }
        _ => a == b,
    }
}

/// The JSON value of a `json` field's value, parsed when it is stored text.
fn json_of(value: &Value) -> Option<std::borrow::Cow<'_, serde_json::Value>> {
    match value {
        Value::Json(json) => Some(std::borrow::Cow::Borrowed(json)),
        // A text that does not parse gives no value, so `same_value` is false: the field counts as changed and its write
        // rule is checked. The error fails closed.
        Value::StoredJson(stored) => stored.value().ok().map(std::borrow::Cow::Owned),
        _ => None,
    }
}

/// Structural equality of two JSON values in which two numbers are equal when they denote the same
/// number, whatever their text: both are the same integer, or both parse to the same `f64` (`1.50` and
/// `1.5`, `1` and `1.0`). The key order of an object does not count.
fn same_json(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value as J;
    match (a, b) {
        (J::Number(x), J::Number(y)) => match (x.as_i128(), y.as_i128()) {
            (Some(x), Some(y)) => x == y,
            _ => x.as_f64().zip(y.as_f64()).is_some_and(|(x, y)| x == y),
        },
        (J::Array(x), J::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_json(x, y)),
        (J::Object(x), J::Object(y)) => x.len() == y.len() && x.iter().all(|(key, x)| y.get(key).is_some_and(|y| same_json(x, y))),
        _ => a == b,
    }
}

/// The fields that an insert sent (`sent`, the keys before defaults) whose write rule it must check, in
/// name order: each field with a write rule whose value in the new row (normalized) differs from the
/// value that the server would fill when the field is left out (`apply_defaults`: the default, else null
/// for a field that can hold null). A required field with no default has no such value: its rule is
/// checked whenever it is sent. "Differs" is `same_value`. The comparison is with the default of the
/// schema, which every user knows, and not with a stored row, so nothing hidden can leak.
pub(crate) fn insert_changes<'a>(spec: &Collection, sent: &'a BTreeSet<String>, row: &Row) -> Vec<&'a str> {
    sent.iter()
        .filter(|name| {
            let Some(field) = spec.fields.get(name.as_str()) else { return false };
            let filled = match &field.default {
                Some(default) => Some(normalize_value(&field.field_type, default.clone())),
                None => field.nullable().then_some(Value::Null),
            };
            let differs = match (filled.as_ref(), row.get(name.as_str())) {
                (Some(filled), Some(value)) => !same_value(filled, value),
                (filled, value) => filled != value,
            };
            field.write.is_some() && differs
        })
        .map(String::as_str)
        .collect()
}

/// The fields that a `row_too_large` may name: what the write sent, and for a user what that user may read in `row`.
/// Server code gets only what it sent: its refusal can reach a client.
fn may_name<'a>(spec: &'a Collection, authority: &'a Authority, sent: &'a BTreeSet<String>, row: &'a Row) -> impl Fn(&str) -> bool + 'a {
    move |field| sent.contains(field) || authority.user().is_some_and(|user| spec.visible_fields(row, user).contains(field))
}

/// Each key must be a field with a value that fits it. With `complete`, every field must be present.
/// The values must be normalized first. The `max_bytes` of a field binds only a field that `written` names (an update
/// is not refused for a stored value of a field that it does not write). `may_name` is that of `check_row_size`.
fn check_types(
    name: &CollectionName,
    spec: &Collection,
    row: &Row,
    complete: bool,
    written: &dyn Fn(&str) -> bool,
    may_name: &dyn Fn(&str) -> bool,
) -> Result<(), WriteError> {
    for (field, value) in row {
        let Some(spec_field) = spec.fields.get(field) else {
            return Err(invalid_field(name, field, format!("field \"{field}\" does not exist")));
        };
        let problem = if written(field) { value_problem(spec_field, value) } else { type_problem(spec_field, value) };
        if let Some(problem) = problem {
            return Err(invalid_field(name, field, format!("field \"{field}\" {problem}")));
        }
    }
    if complete && let Some(field) = spec.fields.keys().find(|field| !row.contains_key(*field)) {
        return Err(invalid_field(name, field, format!("field \"{field}\" is missing")));
    }
    check_row_size(name, row, may_name)
}

fn invalid_field(name: &CollectionName, field: &str, message: String) -> WriteError {
    WriteError::InvalidRow { collection: name.clone(), message, field: Some(field.to_string()) }
}

/// Refuses a value that a write sends (the row of an insert, the `set` of an update) above the `maxBytes` of its
/// field. It runs before a hook gets a copy of the values. An unknown field passes here: `check_types` refuses it.
fn check_max_bytes(name: &CollectionName, spec: &Collection, sent: &Row) -> Result<(), WriteError> {
    for (field, value) in sent {
        if let Some(problem) = spec.fields.get(field).and_then(|spec_field| limit_problem(spec_field, value)) {
            return Err(invalid_field(name, field, format!("field \"{field}\" {problem}")));
        }
    }
    Ok(())
}

/// [`check_max_bytes`] for all the ops of a write, so that a write that one op refuses runs no guard and no hook of
/// another op. An unknown collection passes: `apply` refuses it.
pub(crate) fn check_batch_max_bytes(schema: &Schema, ops: &[Op]) -> Result<(), WriteError> {
    for op in ops {
        let (collection, sent) = match op {
            Op::Insert { collection, row } => (collection, row),
            Op::Update { collection, set, .. } => (collection, set),
            Op::Delete { .. } => continue,
        };
        if let Some(spec) = schema.collections.get(collection) {
            check_max_bytes(collection, spec, sent)?;
        }
    }
    Ok(())
}

/// The bytes that SQLite's record of a row needs beside the fields: `_version`, `_seq` and the sizes of the record.
const ROW_OVERHEAD_BYTES: usize = 128;

/// Refuses a row above [`MAX_STORED_VALUE_BYTES`] before SQLite does, and names its largest field of those that
/// `may_name` allows (a field that the writer cannot read must not be told to be large). It counts not less
/// than SQLite's record: each value at its text or 8 bytes, and 9 bytes of header for each field. It runs on the values
/// of a write before a rule or a statement binds them, and on the whole row.
fn check_row_size(name: &CollectionName, row: &Row, may_name: &dyn Fn(&str) -> bool) -> Result<(), WriteError> {
    let value_bytes = |value: &Value| match value {
        Value::Null => 0,
        Value::Text(_) | Value::Json(_) | Value::StoredJson(_) => text_bytes(value),
        Value::Bool(_) | Value::Int(_) | Value::Real(_) => 8,
    };
    let bytes = row.values().fold(ROW_OVERHEAD_BYTES, |sum, value| sum.saturating_add(value_bytes(value)).saturating_add(9));
    if bytes <= MAX_STORED_VALUE_BYTES {
        return Ok(());
    }
    let named = row.iter().filter(|(field, _)| may_name(field));
    let largest = named.max_by_key(|(_, value)| value_bytes(value)).map(|(field, _)| field.clone());
    Err(WriteError::RowTooLarge { collection: name.clone(), field: largest })
}

/// The most bytes of what `_writes` stores with the key of a job write: its row has the store limit, and 4 KiB of it
/// are for the other columns.
const MAX_STORED_ANSWER_BYTES: usize = MAX_STORED_VALUE_BYTES - 4096;

/// Refuses an answer of a job key that does not fit in its row.
pub(crate) fn check_answer_size(answer: Option<&str>, created: Option<&str>) -> Result<(), WriteError> {
    let bytes = answer.map_or(0, str::len).saturating_add(created.map_or(0, str::len));
    if bytes > MAX_STORED_ANSWER_BYTES { Err(WriteError::AnswerTooLarge) } else { Ok(()) }
}

/// Refuses a new row whose id is no ULID. Only an insert is checked: the merged row of an update keeps
/// the stored id, and a row that exists is not checked again. The message does not hold the id. An id
/// that is not text is refused before, by the type check.
pub(crate) fn check_new_id(name: &CollectionName, row: &Row) -> Result<(), WriteError> {
    match row.get("id") {
        Some(Value::Text(id)) if !crate::names::is_ulid(id) => Err(WriteError::InvalidRow {
            collection: name.clone(),
            message: "the id must be a ULID (26 characters, upper case)".into(),
            field: Some("id".into()),
        }),
        _ => Ok(()),
    }
}

/// Fills each field that an insert leaves out: with its default, else with null when the field can
/// hold null. The server does this, not the column's `DEFAULT`, so that the create rule, the hook and
/// the change feed see the row that is stored. A required field with no default stays missing, and the
/// type check refuses it.
fn apply_defaults(spec: &Collection, row: &mut Row) {
    for (name, field) in &spec.fields {
        if row.contains_key(name) {
            continue;
        }
        if let Some(default) = &field.default {
            row.insert(name.clone(), default.clone());
        } else if field.nullable() {
            row.insert(name.clone(), Value::Null);
        }
    }
}

/// The value as its field holds it, where JSON cannot keep the types apart: an integer for a real
/// field becomes a real (JSON and JavaScript do not keep 2.0 apart from 2); a plain value for a `json`
/// field becomes a JSON value, and a JSON `null` becomes null. A value that does not convert stays as
/// it is, so that the rule sees it and the type check then refuses it.
#[expect(
    clippy::cast_precision_loss,
    reason = "a real field holds an f64 like SQLite's REAL; an integer beyond 2^53 rounds, as SQLite rounds it"
)]
pub(crate) fn normalize_value(field_type: &FieldType, value: Value) -> Value {
    use serde_json::Value as J;
    match (field_type, value) {
        (FieldType::Real, Value::Int(int)) => Value::Real(int as f64),
        (FieldType::Json, Value::Json(J::Null)) => Value::Null,
        // Only raw SQL stores the text `null`; it is null, as its parsed value was. JSON white space may be around it.
        (FieldType::Json, Value::StoredJson(stored)) if stored.text().trim_matches([' ', '\t', '\n', '\r']) == "null" => Value::Null,
        (FieldType::Json, Value::Bool(flag)) => Value::Json(J::Bool(flag)),
        (FieldType::Json, Value::Int(int)) => Value::Json(J::from(int)),
        (FieldType::Json, Value::Real(real)) => serde_json::Number::from_f64(real).map_or(Value::Real(real), |n| Value::Json(J::Number(n))),
        (FieldType::Json, Value::Text(text)) => Value::Json(J::String(text)),
        (_, value) => value,
    }
}

pub(crate) fn normalize(spec: &Collection, row: &mut Row) {
    for (field, value) in row.iter_mut() {
        if let Some(spec_field) = spec.fields.get(field) {
            *value = normalize_value(&spec_field.field_type, std::mem::replace(value, Value::Null));
        }
    }
}

/// Checks that each relation of the row points to a row that exists, in the write's transaction, so
/// that the error names the field (SQLite's foreign-key error does not). With `old`, a relation that
/// the update does not change is not checked again. The check reads the target table without its read
/// rule: it tells a user whether an id exists there, which the error code shows.
fn check_relations(conn: &Connection, name: &CollectionName, spec: &Collection, row: &Row, old: Option<&Row>) -> Result<(), WriteError> {
    for (field_name, field) in &spec.fields {
        let FieldType::Relation { target, .. } = &field.field_type else { continue };
        let Some(Value::Text(target_id)) = row.get(field_name) else { continue };
        if old.is_some_and(|old| old.get(field_name) == row.get(field_name)) {
            continue;
        }
        // A row may point to itself: SQLite checks the key at the end of the statement.
        if target == name && row.get("id") == row.get(field_name) {
            continue;
        }
        // The table name comes from a validated schema name, so it is safe as a quoted identifier.
        let sql = format!("SELECT EXISTS (SELECT 1 FROM \"{}\" WHERE \"id\" = ?)", target.table());
        let exists: bool = conn.query_row(&sql, [target_id], |r| r.get(0)).map_err(write_storage)?;
        if !exists {
            tracing::debug!(collection = %name, field = %field_name, target = %target, "a relation points to no row");
            return Err(WriteError::InvalidRow {
                collection: name.clone(),
                message: format!("field \"{field_name}\": collection \"{target}\" has no row with id \"{target_id}\""),
                field: Some(field_name.clone()),
            });
        }
    }
    Ok(())
}

/// The stored row `id` with every field and `_version`, with no rule: for the write path and `check_on`.
pub(crate) fn read_row(conn: &Connection, name: &CollectionName, spec: &Collection, id: &RowId) -> Result<Option<Row>, WriteError> {
    let condition = Condition {
        definition: spec,
        source: plain_source(name),
        sql: format!("{ROW_ALIAS}.\"id\" = ?"),
        params: vec![Scalar::Text(id.to_string())],
        source_params: 0,
        order_by: format!("{ROW_ALIAS}.\"id\" COLLATE BINARY ASC"),
        masked: false,
        columns: ReadColumns::all(spec),
    };
    let rows = select_rows(conn, name, &condition, None).map_err(write_storage)?;
    Ok(rows.into_iter().next())
}

/// What a statement did, for the mapping of its SQLite error.
#[derive(Clone, Copy, PartialEq)]
enum Statement {
    Insert,
    Update,
    Delete,
}

/// The messages of trigger checks that are a refusal of the row, not a fault of the store, each with the field at fault.
pub(crate) const CHECK_TRIGGER_MESSAGES: &[(&str, &str)] = &[("group_name_length", "name")];

/// The field at fault of a trigger message on the list `CHECK_TRIGGER_MESSAGES`; `None` for any other message.
fn check_trigger_field(message: Option<&str>) -> Option<&'static str> {
    let text = message?;
    CHECK_TRIGGER_MESSAGES.iter().find(|(known, _)| *known == text).map(|(_, field)| *field)
}

/// Maps a constraint failure to the client's code; any other failure is `storage`.
/// `spec` is the collection's definition, for the fields of a unique index that SQLite names by its index name.
fn sqlite_error(name: &CollectionName, id: &RowId, spec: Option<&Collection>, statement: Statement, error: rusqlite::Error) -> WriteError {
    // A refusal of the auth guard (for example of a trigger that the statement sets off) names the table and the
    // column; this runs on the thread that prepared the statement.
    let error = crate::guard::explain(error);
    let rusqlite::Error::SqliteFailure(failure, message) = &error else {
        return WriteError::Storage(format!("collection \"{name}\", id \"{id}\": {error}"));
    };
    let detail = || message.clone().unwrap_or_else(|| "a constraint failed".into());
    // A trigger of the written table that writes the audit log (design 4.4, plan risk R7).
    if message.as_deref().is_some_and(crate::audit::is_read_only_refusal) {
        return WriteError::AuditReadOnly;
    }
    match failure.extended_code {
        rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY => WriteError::Conflict { collection: name.clone(), id: id.clone() },
        rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE => unique_failure(name, id, spec, message.as_deref()),
        // An `ON DELETE RESTRICT` action fails with SQLITE_CONSTRAINT_TRIGGER, and a `NO ACTION` key with
        // SQLITE_CONSTRAINT_FOREIGNKEY; both say "FOREIGN KEY constraint failed" (see tests/sqlite_facts.rs).
        rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY | rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
            if statement == Statement::Delete && detail().contains("FOREIGN KEY") =>
        {
            tracing::debug!(collection = %name, id = %id, "a restrict relation blocks a delete");
            WriteError::Referenced { collection: name.clone(), id: id.clone() }
        }
        // SQLite's message does not name the column; `check_relations` names it before the statement runs.
        rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY => WriteError::InvalidRow {
            collection: name.clone(),
            message: format!("row \"{id}\": a relation points to a row that does not exist ({})", detail()),
            field: None,
        },
        // A named check of a trigger is a refusal of the row, not a fault of the store.
        rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER if check_trigger_field(message.as_deref()).is_some() => WriteError::InvalidRow {
            collection: name.clone(),
            message: format!("row \"{id}\": {}", detail()),
            field: check_trigger_field(message.as_deref()).map(str::to_string),
        },
        // `check_row_size` refuses such a row first and names a field: this covers what it does not count.
        rusqlite::ffi::SQLITE_TOOBIG => WriteError::RowTooLarge { collection: name.clone(), field: None },
        rusqlite::ffi::SQLITE_CONSTRAINT_NOTNULL | rusqlite::ffi::SQLITE_CONSTRAINT_CHECK | rusqlite::ffi::SQLITE_CONSTRAINT_DATATYPE => {
            WriteError::InvalidRow { collection: name.clone(), message: format!("row \"{id}\": {}", detail()), field: None }
        }
        _ => WriteError::Storage(format!("collection \"{name}\", id \"{id}\": {error}")),
    }
}

/// A UNIQUE failure. SQLite's text is `UNIQUE constraint failed: <table>.<column>, ...` or, for some indexes,
/// `UNIQUE constraint failed: index '<name>'`: the name is resolved to its fields by the schema (`index_name`). A
/// failure on `id` alone is the `id` of the write's row (the primary key, as SQLite can report it for a text key):
/// `Conflict` names that id, which the caller sent. Any other index is `Taken`, which names the fields and no row. When
/// the fields cannot be found (no text, another form, an index name that the schema does not have), that is a
/// storage error with the text as its cause: never a `Taken` with no field.
fn unique_failure(name: &CollectionName, id: &RowId, spec: Option<&Collection>, detail: Option<&str>) -> WriteError {
    let unknown = || {
        WriteError::Storage(format!(
            "collection \"{name}\": a UNIQUE constraint failed, and its fields cannot be found (SQLite said: {})",
            detail.unwrap_or("nothing")
        ))
    };
    let Some(list) = detail.and_then(|detail| detail.strip_prefix("UNIQUE constraint failed: ")) else { return unknown() };
    let fields: Vec<String> = match list.strip_prefix("index '").and_then(|rest| rest.strip_suffix('\'')) {
        Some(index) => {
            let table = name.table();
            let found = spec.and_then(|spec| spec.indexes.iter().find(|i| i.unique && index_name(&table, &i.fields) == index));
            match found {
                Some(found) => found.fields.clone(),
                None => return unknown(),
            }
        }
        None => list.split(", ").map(|column| column.rsplit('.').next().unwrap_or(column).to_string()).collect(),
    };
    if fields.is_empty() || fields.iter().any(String::is_empty) {
        return unknown();
    }
    if fields == ["id"] {
        return WriteError::Conflict { collection: name.clone(), id: id.clone() };
    }
    WriteError::Taken { collection: name.clone(), fields }
}

/// The layer of a record write (ruling 24 of plan 4a-2): while the statement of the write is prepared, a trigger of the
/// written table that reads or writes the table of a package that the package of the collection cannot address is
/// refused. The layer is of the package that owns the collection: a collection of core has no such layer, and a database
/// with no packages (`Feed::access`) none.
struct RecordLayer {
    refused: Arc<Mutex<Option<String>>>,
    _pushed: Option<authorizer::Pushed>,
}

impl RecordLayer {
    /// # Errors
    ///
    /// A `storage` error when the triggers of the database cannot be read: the write must not run unchecked.
    fn push(conn: &Connection, feed: &Feed<'_>, collection: &CollectionName) -> Result<RecordLayer, WriteError> {
        let refused = Arc::new(Mutex::new(None));
        let scope =
            feed.access.zip(collection.package()).map(|(access, package)| SqlScope { package: package.clone(), access: access.clone() });
        let pushed = match scope {
            None => None,
            Some(scope) => {
                let sink = refused.clone();
                let mut peers = crate::raw_sql::PeerCheck::new(scope, "a record write", conn, feed.triggers)
                    .map_err(|error| write_storage(format!("the triggers of the database cannot be read: {error}")))?;
                Some(authorizer::push(Box::new(move |context| match peers.refusal(context) {
                    Some(message) => {
                        sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_with(|| message.clone());
                        Err(message)
                    }
                    None => Ok(()),
                })))
            }
        };
        Ok(RecordLayer { refused, _pushed: pushed })
    }

    /// The result of the statement, or the refusal of the layer when it made the statement fail.
    fn finish<T>(self, result: Result<T, WriteError>) -> Result<T, WriteError> {
        let refused = self.refused.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        match refused {
            Some(message) => Err(WriteError::NotAPeer(message)),
            None => result,
        }
    }
}

/// Inserts the row with `_seq` set to the commit's number `seq`.
fn insert_row(conn: &Connection, name: &CollectionName, spec: &Collection, row: &Row, seq: i64, version: i64) -> Result<(), WriteError> {
    let fields: Vec<&String> = spec.fields.keys().collect();
    let mut columns: Vec<String> = fields.iter().map(|f| format!("\"{f}\"")).collect();
    columns.push(format!("\"{SEQ}\""));
    columns.push("\"_version\"".into());
    let marks = vec!["?"; columns.len()].join(", ");
    let text = format!("INSERT INTO \"{}\" ({}) VALUES ({marks})", name.table(), columns.join(", "));
    let id = id_text(row);
    let (seq_value, version_value) = (Value::Int(seq), Value::Int(version));
    let params = fields.iter().map(|f| &row[*f]).chain([&seq_value, &version_value]);
    conn.execute(&text, rusqlite::params_from_iter(params)).map_err(|e| sqlite_error(name, &id, Some(spec), Statement::Insert, e))?;
    Ok(())
}

/// The row's `id`; empty when it has none, which `check_types` refuses before a write.
pub(crate) fn id_text(row: &Row) -> RowId {
    match row.get("id") {
        Some(Value::Text(id)) => RowId::from(id.as_str()),
        _ => RowId::default(),
    }
}

/// Updates the row from its stored form `old` to `new`, raises its `_version` and sets its `_seq` to the commit's number
/// `seq`. Only the fields whose value in `new` differs from `old` are assigned: the auth guard refuses each `UPDATE` that
/// names a guarded column of `users` (`superuser`, `email`, ...) outside the auth scope, also with its stored value, and a
/// client's write of an extra field of `users` runs outside that scope. `old` is the raw stored row and `new` is
/// normalized, so a normalize that changed the stored form of a guarded column would assign it (and the guard would
/// refuse the write).
fn update_row(
    conn: &Connection,
    name: &CollectionName,
    spec: &Collection,
    id: &RowId,
    old: &Row,
    new: &Row,
    seq: i64,
) -> Result<(), WriteError> {
    let fields: Vec<&String> = spec.fields.keys().filter(|f| *f != "id" && old.get(*f) != Some(&new[*f])).collect();
    let mut assignments: Vec<String> = fields.iter().map(|f| format!("\"{f}\" = ?")).collect();
    assignments.push("\"_version\" = \"_version\" + 1".into());
    assignments.push(format!("\"{SEQ}\" = ?"));
    let text = format!("UPDATE \"{}\" SET {} WHERE \"id\" = ?", name.table(), assignments.join(", "));
    let (seq_value, id_value) = (Value::Int(seq), Value::Text(id.to_string()));
    let params = fields.iter().map(|f| &new[*f]).chain([&seq_value, &id_value]);
    let changed =
        conn.execute(&text, rusqlite::params_from_iter(params)).map_err(|e| sqlite_error(name, id, Some(spec), Statement::Update, e))?;
    expect_one(changed, name, id)
}

fn delete_row(conn: &Connection, name: &CollectionName, id: &RowId) -> Result<(), WriteError> {
    let text = format!("DELETE FROM \"{}\" WHERE \"id\" = ?", name.table());
    let changed = conn.execute(&text, [id.as_str()]).map_err(|e| sqlite_error(name, id, None, Statement::Delete, e))?;
    expect_one(changed, name, id)
}

fn expect_one(changed: usize, name: &CollectionName, id: &RowId) -> Result<(), WriteError> {
    if changed == 1 { Ok(()) } else { Err(WriteError::NotFound { collection: name.clone(), id: id.clone() }) }
}

/// What the write path reads from the writer thread's change capture.
pub(crate) struct Feed<'a> {
    pub(crate) capture: &'a Capture,
    pub(crate) tables: &'a BTreeMap<String, CollectionName>,
    pub(crate) columns: &'a BTreeMap<CollectionName, Vec<String>>,
    /// The `file` fields of each collection that has some (`files::refs::file_fields`).
    pub(crate) file_fields: &'a BTreeMap<CollectionName, Vec<String>>,
    /// The `yjs` fields of each collection that has some (`yjs::yjs_fields`).
    pub(crate) yjs_fields: &'a BTreeMap<CollectionName, Vec<String>>,
    /// The triggers of the auth guard (`AuthGuard::triggers`), whose statements raw SQL lets through; none before the
    /// guard is set.
    pub(crate) auth_triggers: &'static [&'static str],
    /// The installed packages and their peers (`Options::packages`); `None`: the triggers of a record write are not
    /// checked by package.
    pub(crate) access: Option<&'a Arc<PackageAccess>>,
    /// The triggers of the database as the writer connection last read them, for the checks of `access`.
    pub(crate) triggers: &'a TriggerMap,
    /// The live watches: the stamping pass writes the departures of their scopes (ruling 14 of plan dav-1b).
    pub(crate) watched: &'a WatchSet,
    /// The collections that the audit log records (`Schema::audit` of the writer's schema): the commit writes their rows.
    pub(crate) audit: &'a AuditSet,
    /// The `after` hooks of the current generation (`Database::set_after_hooks`): the commit writes the rows of their runs.
    pub(crate) after: &'a AfterSet,
}

/// The triggers of `guard`, for [`Feed::auth_triggers`].
fn auth_triggers(guard: Option<AuthGuard>) -> &'static [&'static str] {
    guard.map_or(&[], |guard| guard.triggers)
}

/// Raises by one the `_version` of each row that a `setNull` action of the delete statement changed,
/// and sets its `_seq` to the commit's number `seq`; SQLite's action does neither. `start` is the
/// number of changes the capture had before the statement.
///
/// The rows that point to the named row are nulled before the statement, with their version and number
/// (`null_direct_relations`, `direct` rows, for the log); SQLite's action finds none of them. So this pass
/// raises the rows that a cascade below the named row nulls.
///
/// The writer runs no update between `start` and this pass, so each update recorded since `start` is a
/// foreign-key action: the schema's relations have only `ON DELETE` actions, and only `SET NULL`
/// updates a row. A row with two such fields is raised once. A row that the same statement also deletes is not found, and the
/// update changes nothing. Each version update is captured too, and `to_changes` merges it with the
/// action's change into one change: the row before the action, and the row after the raise.
///
/// Cost: one pass over the changes of this statement in memory, and one `UPDATE` by primary key per
/// nulled row. A delete that nulls no row runs no extra statement.
fn version_set_null_rows(conn: &Connection, feed: &Feed<'_>, start: usize, seq: i64, direct: usize) -> Result<(), WriteError> {
    let mut deleted = 0_usize;
    let mut nulled: BTreeSet<(CollectionName, String)> = BTreeSet::new();
    feed.capture.visit_since(start, |change| match (&change.old, &change.new) {
        (Some(_), None) => deleted += 1,
        (Some(_), Some(_)) => {
            // A table that is not a collection has no version to raise and sends no change.
            let Some(name) = feed.tables.get(&change.table) else { return };
            match feed.columns.get(name).and_then(|names| raw_id(change, names)) {
                Some(id) => {
                    nulled.insert((name.clone(), id.to_string()));
                }
                None => tracing::error!(collection = %name, "a row that a set-null action changed has no text id; its version stays"),
            }
        }
        _ => {}
    });
    for (name, id) in &nulled {
        // The table name comes from a validated schema name, so it is safe as a quoted identifier.
        let sql = format!("UPDATE \"{}\" SET \"_version\" = \"_version\" + 1, \"{SEQ}\" = ?1 WHERE \"id\" = ?2", name.table());
        conn.prepare_cached(&sql)
            .and_then(|mut statement| statement.execute(rusqlite::params![seq, id]))
            .map_err(|e| sqlite_error(name, &RowId::from(id.as_str()), None, Statement::Update, e))?;
    }
    // The named row is one of the deletes.
    tracing::debug!(cascaded = deleted.saturating_sub(1), direct, set_null = nulled.len(), "a delete ran its relations' actions");
    Ok(())
}

/// Nulls each field that points to the row `id` of `target` with a `setNull` relation, before the delete of that row:
/// one statement for each collection with such a field. The statement also raises the `_version` of each row that it
/// changes by one and sets its `_seq` to the commit's number, so each row has one change, and no row is left for
/// `version_set_null_rows`. Returns the number of rows changed.
///
/// A row with two such fields is changed once. The statement is a record write of the child's table: it runs in the
/// layer of the child's package (`RecordLayer`), and its changes are record changes, as those of SQLite's action are.
/// SQLite's own action still runs at the delete and finds no row; it nulls the rows below a cascade, which this
/// function does not reach.
///
/// Cost: one `UPDATE` for each collection with such a field, which finds its rows as SQLite's action does (by the
/// index of the field, when it has one).
fn null_direct_relations(w: &Writing<'_, '_>, target: &CollectionName, id: &RowId) -> Result<usize, WriteError> {
    let mut changed = 0_usize;
    for (child, spec) in &w.schema.collections {
        let fields: Vec<&String> = spec
            .fields
            .iter()
            .filter(
                |(_, field)| matches!(&field.field_type, FieldType::Relation { target: to, on_delete: OnDelete::SetNull } if to == target),
            )
            .map(|(name, _)| name)
            .collect();
        // A collection with no table yet (not migrated) has no row to null.
        if fields.is_empty() || !w.feed.columns.contains_key(child) {
            continue;
        }
        // The names come from a validated schema, so they are safe as quoted identifiers.
        let assignments: Vec<String> = match fields.as_slice() {
            [field] => vec![format!("\"{field}\" = NULL")],
            fields => {
                fields.iter().map(|field| format!("\"{field}\" = CASE WHEN \"{field}\" = ?2 THEN NULL ELSE \"{field}\" END")).collect()
            }
        };
        let conditions: Vec<String> = fields.iter().map(|field| format!("\"{field}\" = ?2")).collect();
        let text = format!(
            "UPDATE \"{}\" SET {}, \"_version\" = \"_version\" + 1, \"{SEQ}\" = ?1 WHERE {}",
            child.table(),
            assignments.join(", "),
            conditions.join(" OR ")
        );
        let layer = RecordLayer::push(w.conn, w.feed, child)?;
        let done = w
            .conn
            .execute(&text, rusqlite::params![w.batch.seq, id.as_str()])
            .map_err(|e| sqlite_error(child, id, Some(spec), Statement::Update, e));
        changed = changed.saturating_add(finish_record(w.feed, layer.finish(done))?);
    }
    Ok(changed)
}

/// What the ops of one batch share: the commit's number, the versions of the rows that it deleted, the hook
/// time so far, and an error that fails the transaction whatever a hook does with it.
pub(crate) struct Batch {
    pub(crate) seq: i64,
    pub(crate) deleted: Deleted,
    pub(crate) clock: HookClock,
    /// Set when a nested write fails in a way that is not a decision about its ops (a time-out, a depth above
    /// the limit, a failure of the session or of SQLite): a hook can catch the error of its database call, but
    /// the transaction still rolls back.
    pub(crate) fatal: Option<WriteError>,
    /// The rows that the enqueues of the transaction added to `_jobs`: the transaction commits when it is above 0 (an
    /// enqueue is a change, plan 2 E10), and after its commit the writer wakes the job runner.
    pub(crate) jobs_added: usize,
    /// The deletes that the transaction accepted as drains (rows of `_drains`, `accept_drain`): it commits when it is
    /// above 0, as for an enqueue.
    pub(crate) drains_added: usize,
    /// The KV writes (a set or a delete) of the transaction: it commits when it is above 0, as for an enqueue.
    pub(crate) kv_written: usize,
    /// The marks of the record of seeding that the transaction wrote (`seed.mark`): it commits when it is above 0, as for a
    /// KV write, because a put that changes no field still sets the run of its row.
    pub(crate) seeded_written: usize,
    /// The outcome of each Yjs batch of the transaction (`TxRequest::YjsAppend`): it commits when one was appended, and
    /// after its commit the writer gives them to `Options::on_yjs_append`.
    pub(crate) yjs_appended: Vec<crate::yjs::Appended>,
    /// The Yjs versions of the transaction (`TxRequest::YjsVersion`): it commits when it is above 0.
    pub(crate) yjs_versions: usize,
    /// The done-marks of build hooks that the transaction wrote (`TxRequest::BuildDone`): it commits when it is above 0,
    /// also when the hook changed no row.
    pub(crate) build_marks: usize,
    /// The events of packages that the commit writes as audit rows (`crate::audit::write_rows`): the transaction commits
    /// when it has one, also with no other change. At most [`crate::audit::MAX_AUDIT_EVENTS`].
    pub(crate) events: Vec<crate::audit::AuditEvent>,
    /// The writes of the explicit transaction of a job run at an order number (`TxRequest::JobBegin`).
    pub(crate) job: Option<crate::job_tx::JobTx>,
    /// The raw statements of the transaction that can write: a raw statement that only reads is no write of a job.
    pub(crate) raw_writes: usize,
}

impl Batch {
    /// The state of a new transaction whose commit gets the number `seq`.
    pub(crate) fn new(seq: i64) -> Batch {
        Batch {
            seq,
            deleted: Deleted::default(),
            clock: HookClock::default(),
            fatal: None,
            jobs_added: 0,
            drains_added: 0,
            kv_written: 0,
            seeded_written: 0,
            yjs_appended: Vec::new(),
            yjs_versions: 0,
            build_marks: 0,
            events: Vec::new(),
            job: None,
            raw_writes: 0,
        }
    }

    /// Adds `event` to the commit, after the check of its collection against `schema` (the schema of the writer).
    ///
    /// # Errors
    ///
    /// `audit_event` for a collection that the schema does not have, and for an event past the
    /// [`crate::audit::MAX_AUDIT_EVENTS`] of one commit. Nothing is added.
    pub(crate) fn add_event(&mut self, schema: &Schema, event: crate::audit::AuditEvent) -> Result<(), WriteError> {
        event.check_in(schema)?;
        if self.events.len() >= crate::audit::MAX_AUDIT_EVENTS {
            return Err(WriteError::AuditEvent(format!("a commit has at most {} events", crate::audit::MAX_AUDIT_EVENTS)));
        }
        self.events.push(event);
        Ok(())
    }
}

/// The hook time of one transaction (spec section 8.7).
#[derive(Default)]
pub(crate) struct HookClock {
    /// The CPU time of the outermost hook calls so far, as each session reported it (`HookOutcome::cpu`). The CPU time
    /// of a nested call is inside the CPU time of the call that made it, so it does not count again.
    used: Duration,
    /// The wall time of the outermost hook calls so far, from the send to the result, on the clock of the writer's
    /// [`HookTimer`]. A nested call is inside the time of the call that made it, so it does not count again.
    wall: Duration,
    /// The hook calls so far, nested calls too.
    calls: usize,
    /// The collections of the hooks that ran.
    collections: BTreeSet<CollectionName>,
}

impl HookClock {
    /// Counts the `calls` seat hook calls of one op (`crate::seat`), which used `cpu` CPU time and `wall` wall time
    /// together: in the hook time of the transaction when they are `outermost` (not inside a hook), as `call_hook`
    /// counts a call.
    pub(crate) fn count_seat(&mut self, cpu: Duration, wall: Duration, calls: usize, outermost: bool) {
        if outermost {
            self.used = self.used.saturating_add(cpu);
            self.wall = self.wall.saturating_add(wall);
        }
        self.calls += calls;
    }
}

/// The deadline of a hook call (or the end of an explicit transaction): its wall end and the limit that sets it, and
/// for a hook call its CPU budget and the limit that sets that.
#[derive(Clone, Copy)]
pub(crate) struct Deadline {
    /// The wall end on the clock of the writer's [`HookTimer`]: each check of the writer compares it with
    /// `HookTimer::now`. The end of a scope (`TxScope`), of a raw statement and of a stamp is this wall end.
    pub(crate) at: Instant,
    /// The same end on the real clock, made at the same time as `at`: a session gets it, because a session waits on
    /// the real clock. It is read from the real clock just after `at` is read from the timer: with [`SystemTimer`]
    /// it is `at` or a moment later, never earlier.
    pub(crate) real: Instant,
    /// The limit of the wall end.
    pub(crate) limit: Limit,
    /// The CPU time that the call can use, and the limit that sets it. `None` for an end with no CPU budget (the end of
    /// an explicit transaction, of a raw statement, of a migration).
    pub(crate) cpu: Option<(Duration, Limit)>,
}

impl Deadline {
    /// The wall end `duration` from now, on the clock of `timer` and on the real clock, with no CPU budget. With a held
    /// timer (`HookTimer::held`) `real` is `at`: the session reads it on the timer's clock, and no wait ends by real
    /// time.
    pub(crate) fn after(timer: &dyn HookTimer, duration: Duration, limit: Limit) -> Deadline {
        let at = later(timer.now(), duration);
        let real = if timer_is_held(timer) { at } else { later(Instant::now(), duration) };
        Deadline { at, real, limit, cpu: None }
    }

    /// The earlier wall end of `self` and `other`; on a tie, `self`. The CPU budget of `self` stays.
    fn earliest(self, other: Option<Deadline>) -> Deadline {
        match other {
            Some(other) if other.at < self.at => Deadline { cpu: self.cpu, ..other },
            _ => self,
        }
    }

    /// The deadline that a session gets: the CPU budget and the wall end on the real clock (on the timer's clock when it
    /// is held).
    pub(crate) fn hook(&self) -> HookDeadline {
        HookDeadline { cpu: self.cpu.map(|(cpu, _)| cpu), wall: self.real }
    }

    /// The limit of the CPU budget (with no budget, the limit of the wall end) and the limit of the wall end, as
    /// `write_error` takes them.
    pub(crate) fn limits(&self) -> (Limit, Limit) {
        (self.cpu.map_or(self.limit, |(_, limit)| limit), self.limit)
    }
}

/// The smaller CPU budget of `first` and `second`; on a tie, `first`.
fn least(first: (Duration, Limit), second: (Duration, Limit)) -> (Duration, Limit) {
    if second.0 < first.0 { second } else { first }
}

/// The wall end of the hooks of a transaction from now: the earliest of the rest of the wall limit for hooks and, in
/// an explicit transaction, the end of `db.transaction`. On a tie the wall limit for hooks names it.
pub(crate) fn hook_wall_end(w: &Writing<'_, '_>) -> Deadline {
    Deadline::after(w.timer.as_ref(), w.limits.wall.saturating_sub(w.batch.clock.wall), Limit::HookWall).earliest(w.cap)
}

/// `now + duration`, or a time far away when the sum does not fit in an `Instant`.
pub(crate) fn later(now: Instant, duration: Duration) -> Instant {
    const FAR: Duration = Duration::from_secs(100 * 365 * 24 * 3600);
    now.checked_add(duration).or_else(|| now.checked_add(FAR)).unwrap_or(now)
}

/// Logs `hooks_slow` when the hook time of the transaction is above one fifth of the transaction limit for hooks.
pub(crate) fn log_slow(clock: &HookClock, limits: &HookLimits, origin: &Origin) {
    if clock.used <= limits.transaction / 5 {
        return;
    }
    let collections: Vec<String> = clock.collections.iter().map(ToString::to_string).collect();
    tracing::warn!(
        event = "hooks_slow",
        request_id = %origin.request_id,
        collections = %collections.join(","),
        calls = clock.calls,
        duration_ms = millis(clock.used),
        "the hooks of one transaction took more than one fifth of their limit"
    );
}

/// The highest `_version` of each row that the batch so far deleted, by collection and id, read from the
/// capture. An insert of such an id starts above it, as above the version that a tombstone of an earlier
/// commit keeps: a client applies "the higher `_version` wins", so the version of an id never goes down
/// while the server remembers the id.
#[derive(Default)]
pub(crate) struct Deleted {
    /// The capture's changes up to here are read.
    pub(crate) read: usize,
    versions: HashMap<(CollectionName, String), i64>,
}

impl Deleted {
    /// The `_version` that a new row `id` of `collection` gets: 1 above the last version of the id that the
    /// server knows (a delete of this batch, or a tombstone), else 1.
    fn version_after(&mut self, conn: &Connection, feed: &Feed<'_>, collection: &CollectionName, id: &RowId) -> Result<i64, WriteError> {
        let recorded = feed.capture.recorded();
        feed.capture.visit_since(self.read, |change| {
            let (Some(name), Some(old)) = (feed.tables.get(&change.table), change.old.as_deref()) else { return };
            let Some(columns) = feed.columns.get(name) else { return };
            let Some(old_id) = id_in(old, columns) else { return };
            if change.new.as_deref().and_then(|new| id_in(new, columns)) == Some(old_id) {
                return;
            }
            let version = deleted_version(old, columns);
            let entry = self.versions.entry((name.clone(), old_id.to_string())).or_insert(version);
            *entry = (*entry).max(version);
        });
        self.read = recorded;
        let stored: Option<i64> = conn
            .prepare_cached("SELECT version FROM _tombstones WHERE collection = ?1 AND id = ?2")
            .and_then(|mut statement| statement.query_row([collection.to_string().as_str(), id.as_str()], |r| r.get(0)).optional())
            .map_err(write_storage)?;
        let batch = self.versions.get(&(collection.clone(), id.to_string())).copied();
        Ok(stored.max(batch).map_or(1, |last| last.saturating_add(1)))
    }
}

/// The `_version` of a row as the capture recorded it before its delete; 1 when it has none that is an integer.
pub(crate) fn deleted_version(old: &[Stored], columns: &[String]) -> i64 {
    match columns.iter().position(|column| column == "_version").and_then(|index| old.get(index)) {
        Some(Stored::Integer(version)) => *version,
        _ => 1,
    }
}

/// The new row of an insert before its rule steps: the keys that the writer sent (before defaults), and
/// the row with the defaults filled, each `yjs` field that it left out given a new document id from `new_id` (fact
/// B3), and its values normalized.
pub(crate) fn prepare_insert(spec: &Collection, mut row: Row, new_id: &mut dyn FnMut() -> String) -> (BTreeSet<String>, Row) {
    let sent: BTreeSet<String> = row.keys().cloned().collect();
    apply_defaults(spec, &mut row);
    crate::yjs::fill_new(spec, &mut row, new_id);
    normalize(spec, &mut row);
    (sent, row)
}

/// The changed fields and the merged row of an update of the stored row `old`, before its rule steps: `set`
/// normalized, and `old` with `set` on it (`merged_row`). A `set` with `id` is refused: a change of id is a
/// fault of the request's shape, not of the data, so it is refused before the rules, whatever the user may do.
/// `apply` and `check_on` both call it, so that `can` judges the rows that the write judges.
pub(crate) fn prepare_update(collection: &CollectionName, spec: &Collection, old: &Row, mut set: Row) -> Result<(Row, Row), WriteError> {
    if set.contains_key("id") {
        return Err(WriteError::InvalidRow {
            collection: collection.clone(),
            message: "field \"id\" cannot be changed".into(),
            field: Some("id".into()),
        });
    }
    normalize(spec, &mut set);
    let new = merged_row(old, &set);
    Ok((set, new))
}

/// The writer's state for the ops of one transaction: its connection, the schema, the capture,
/// the hook limits, the batch, and the deadline of `db.transaction` for an explicit transaction.
pub(crate) struct Writing<'a, 'f> {
    pub(crate) conn: &'a Connection,
    pub(crate) schema: &'a Schema,
    pub(crate) feed: &'a Feed<'f>,
    pub(crate) limits: HookLimits,
    pub(crate) batch: Batch,
    /// The end of an explicit transaction (`Limit::DbTransaction`): no hook deadline of its ops is later.
    /// `None` for a batch.
    pub(crate) cap: Option<Deadline>,
    /// Measures the hook time. Shared, because the progress handler of a raw statement holds a clone.
    pub(crate) timer: &'a Arc<dyn HookTimer>,
    /// The failure point of tests (`Options::request_fault`); always `None` in the product.
    pub(crate) fault: Option<&'a RequestFault>,
    /// The writer's clock: the time of an enqueue (`run_at`, `created_at`).
    pub(crate) clock: &'a Arc<dyn Clock>,
    /// The seed source of a fresh seed run: the id of an enqueued job comes from it.
    pub(crate) seed: Option<&'a SeedSource>,
    /// The fallback count of the job ids of this database (`Database::next_job`).
    pub(crate) next_job: &'a AtomicU64,
    /// The session of the seat check of a write with no session of its own (`crate::seat`); `Absent` for each other.
    pub(crate) seat: crate::seat::SeatSlot,
    /// The cause of a seated system write (`Database::system_write_seated`): the kind of its inserts of `users`, and its
    /// actor. `None` for each other write.
    pub(crate) seat_cause: Option<crate::seat::SeatCause>,
    /// The active ends of the progress handler of `conn` (`crate::progress`): one for each request of server code that
    /// the writer serves now, and one for a raw statement. Shared, so that a request holds its end while it runs.
    pub(crate) ends: std::rc::Rc<crate::progress::Ends>,
    /// The write guards of the Rust packages: the guards of a user's op inside the transaction (`Place::guards_in_tx`).
    pub(crate) guards: &'a crate::WriteGuards,
    /// The chunk of a drain (`Options::drain_chunk_rows`): a delete with more rows to null is accepted and not run.
    pub(crate) drain_chunk: usize,
    /// Set when the transaction accepted a delete (`Tools::drain_mark`).
    pub(crate) drain_mark: &'a AtomicBool,
    /// The row that the last step of its drain deletes in this transaction: its delete runs, with no accept.
    pub(crate) draining: Option<(CollectionName, RowId)>,
}

/// What the writer gives each transaction from its options: the hook limits, the hook timer, the failure point of
/// tests, the clock, the wake of the job runner and the wake of the after runner.
#[derive(Clone, Copy)]
pub(crate) struct Tools<'t> {
    pub(crate) limits: HookLimits,
    pub(crate) timer: &'t Arc<dyn HookTimer>,
    pub(crate) fault: Option<&'t RequestFault>,
    pub(crate) clock: &'t Arc<dyn Clock>,
    /// The seed source of a fresh seed run (`Options::seed`).
    pub(crate) seed: Option<&'t SeedSource>,
    /// The fallback count of the job ids of this database (`Database::next_job`).
    pub(crate) next_job: &'t AtomicU64,
    /// Goes up by one after each commit that added a job (`Database::job_wake`).
    pub(crate) wake: &'t tokio::sync::watch::Sender<u64>,
    /// Goes up by one after each commit that wrote an `after` row (`Database::after_wake`).
    pub(crate) after_wake: &'t tokio::sync::watch::Sender<u64>,
    /// Where a commit of server code writes the mark of its origin (`Origin::mark`); `None` with no guard.
    pub(crate) marks: MarksTable<'t>,
    /// The write guards of the Rust packages (`Database::write_guards`).
    pub(crate) guards: &'t crate::WriteGuards,
    /// The chunk of a drain (`Options::drain_chunk_rows`).
    pub(crate) drain_chunk: usize,
    /// Set when a transaction accepted a delete (`accept_drain`): after the command, the writer wakes the drain runner.
    /// A transaction that rolled back leaves it set; the runner then finds no row.
    pub(crate) drain_mark: &'t AtomicBool,
}

impl Tools<'_> {
    /// Wakes the job runner after an enqueue outside a transaction that added `jobs_added` jobs (none: no wake). A
    /// commit wakes the runners in `finish_batch` (`CommitTools::wake`).
    pub(crate) fn wake_jobs(&self, jobs_added: usize) {
        if jobs_added > 0 {
            self.wake.send_modify(|count| *count += 1);
        }
    }

    /// What the commit step of a commit of `actor` needs ([`CommitTools`]), with `schema`.
    pub(crate) fn audit<'a>(&'a self, schema: &'a Schema, actor: &'a AuditActor) -> CommitTools<'a> {
        CommitTools {
            schema,
            actor,
            seed: self.seed,
            next_id: self.next_job,
            depth_limit: self.limits.depth,
            jobs_added: 0,
            job_wake: self.wake,
            after_wake: self.after_wake,
            events: &[],
        }
    }
}

/// What the commit step (`finish_batch`) needs beside the capture: the schema (the field types of a captured row), the
/// actor of the commit (its audit rows), the source of the row ids (as for a job id: a seed run makes the same ids at
/// each run), the hook depth limit (its `after` rows), and the wakes of the job runner and of the after runner.
#[derive(Clone, Copy)]
pub(crate) struct CommitTools<'a> {
    /// Read for the field types only. The registered collections come from `Feed::audit`, which is the `Schema::audit` of
    /// this same schema: one source.
    pub(crate) schema: &'a Schema,
    pub(crate) actor: &'a AuditActor,
    pub(crate) seed: Option<&'a SeedSource>,
    pub(crate) next_id: &'a AtomicU64,
    /// The deepest hook chain (`HookLimits::depth`): a commit at this depth or deeper writes no `after` row.
    pub(crate) depth_limit: u8,
    /// The jobs that the transaction added (`Batch::jobs_added`; 0 for raw SQL, which does not count them).
    jobs_added: usize,
    /// Goes up by one after each commit that added a job (`Database::job_wake`).
    job_wake: &'a tokio::sync::watch::Sender<u64>,
    /// Goes up by one after each commit that wrote an `after` row (`Database::after_wake`).
    after_wake: &'a tokio::sync::watch::Sender<u64>,
    /// The events of the commit (`Batch::events`), each checked when it joined the commit; empty for each commit path
    /// that has none.
    pub(crate) events: &'a [AuditEvent],
}

impl<'a> CommitTools<'a> {
    /// The same, for a transaction that added `jobs_added` jobs.
    #[must_use]
    pub(crate) fn with_jobs(self, jobs_added: usize) -> Self {
        CommitTools { jobs_added, ..self }
    }

    /// The same, with the audit events `events` of the commit.
    #[must_use]
    pub(crate) fn with_events(self, events: &'a [AuditEvent]) -> Self {
        CommitTools { events, ..self }
    }

    /// Wakes the job runner when the transaction added a job, and the after runner when the commit wrote `after_rows`
    /// rows. Call it after the commit only: a runner that wakes before it finds no row.
    fn wake(&self, after_rows: usize) {
        if self.jobs_added > 0 {
            self.job_wake.send_modify(|count| *count += 1);
        }
        if after_rows > 0 {
            self.after_wake.send_modify(|count| *count += 1);
        }
    }
}

impl<'t> Tools<'t> {
    /// The writer's state for a transaction on `conn`, with `batch` and the end `cap` of an explicit transaction.
    pub(crate) fn writing<'a, 'f>(
        self,
        conn: &'a Connection,
        schema: &'a Schema,
        feed: &'a Feed<'f>,
        batch: Batch,
        cap: Option<Deadline>,
    ) -> Writing<'a, 'f>
    where
        't: 'a,
    {
        Writing {
            conn,
            schema,
            feed,
            limits: self.limits,
            batch,
            cap,
            timer: self.timer,
            fault: self.fault,
            clock: self.clock,
            seed: self.seed,
            next_job: self.next_job,
            seat: crate::seat::SeatSlot::Absent,
            seat_cause: None,
            ends: std::rc::Rc::default(),
            guards: self.guards,
            drain_chunk: self.drain_chunk,
            drain_mark: self.drain_mark,
            draining: None,
        }
    }
}

/// `storage` when the transaction is gone: SQLite rolled it back by itself (for example after SQLITE_FULL,
/// SQLITE_IOERR, SQLITE_NOMEM, SQLITE_BUSY or SQLITE_INTERRUPT). After that each statement would run in autocommit
/// mode and commit at once, so no further statement of the batch may run.
pub(crate) fn transaction_gone(conn: &Connection) -> Option<WriteError> {
    conn.is_autocommit().then(|| WriteError::Storage("the transaction ended inside the batch: SQLite rolled it back".into()))
}

/// Where an op runs: the origin of its write, and for a nested write (a write that a hook makes) the
/// deadline of that hook and the chain of the collections of the hooks above it.
pub(crate) struct Place<'p> {
    pub(crate) origin: &'p Origin,
    /// `None` at nesting 0. A nested write has the deadline of the hook that made it: no limit of its own.
    pub(crate) outer: Option<Deadline>,
    /// The collection of each hook of the chain, from the outermost.
    pub(crate) chain: &'p [CollectionName],
    /// Run the guards of a user's op inside the transaction (`tx.as(user)`, a hook's write of `db.as(user)`).
    /// A client batch never sets it: its guards ran before the transaction.
    pub(crate) guards_in_tx: bool,
    /// Read the stored record of each insert and update for the caller.
    pub(crate) records: bool,
}

/// The id-change refusal of the hook path: the rule ran on the row with the first id.
fn changed_id(collection: CollectionName) -> WriteError {
    WriteError::InvalidRow { collection, message: "field \"id\": a hook cannot change id".into(), field: Some("id".into()) }
}

/// Applies one op of the batch, for `authority`. The rule steps are the three `authorize_*` functions
/// (`crate::authority`); the validation steps run for each authority. A sent value above the `maxBytes` of its field is
/// refused first, before a guard or a `before` hook gets the op; the callers check all the ops of a write the same way
/// before the first one (`check_batch_max_bytes`). With a session, the guards (only with
/// `place.guards_in_tx` and a user) run before the rules, and the `before` hooks run after the rules and the first
/// type check, before the second `normalize`; for a delete, after the rule and
/// before the statement. The values that a hook gives back pass the type check, the id check and the relation
/// check again; the field write rules do not apply to them (spec section 9.2: a hook is full-trust code).
///
/// Returns the stored record of an insert or an update, read as `read_row` reads it, when `place.records`.
pub(crate) fn apply(
    w: &mut Writing<'_, '_>,
    mut session: Option<&mut dyn HookSession>,
    authority: &Authority,
    place: &Place<'_>,
    op: Op,
    expect: Option<i64>,
) -> Result<Option<Row>, WriteError> {
    // Only the core writes the audit log, for each authority (design 4.4): before any rule, guard or hook.
    let target = match &op {
        Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. } => collection,
    };
    if crate::audit::is_audit(target) {
        return Err(WriteError::AuditReadOnly);
    }
    // The JS guards need a session; the guards of the Rust packages run with or without one, after the JS guards.
    let guard_user = authority.user().filter(|_| place.guards_in_tx).cloned();
    // The time of this op's hooks and guards: the record limit covers their CPU time together.
    let mut time = OpTime::default();
    let hook_authority = HookAuthority::of(authority);
    match op {
        Op::Insert { collection, row } => {
            let spec = unknown(w.schema, &collection)?;
            // Every field of `row` here is one that the write sent.
            check_row_size(&collection, &row, &|_| true)?;
            check_max_bytes(&collection, spec, &row)?;
            if let Some(user) = &guard_user {
                if let Some(session) = session.as_deref_mut() {
                    run_guards(w, session, place, &mut time, &collection, Operation::Create, user, Some(&row), None)?;
                }
                let guarded = GuardedOp {
                    user,
                    origin: place.origin,
                    collection: &collection,
                    operation: Operation::Create,
                    values: Some(&row),
                    old: None,
                };
                w.guards.check_op(&guarded)?;
            }
            let (now, seed, next_job) = (w.clock.now_ms(), w.seed, w.next_job);
            let (sent, row) = prepare_insert(spec, row, &mut || crate::jobs::new_job_id(now, seed, next_job));
            // The rules see the new row after defaults and normalization, before the hook and before it is stored.
            authorize_insert(w.conn, w.schema, &collection, spec, authority, &sent, &row)?;
            check_types(&collection, spec, &row, true, &|_| true, &may_name(spec, authority, &sent, &row))?;
            check_new_id(&collection, &row)?;
            let id = id_text(&row);
            let mut row = match session.as_deref_mut() {
                Some(session) => {
                    run_before_hooks(w, session, (place, hook_authority), &mut time, &collection, Operation::Create, row, None)?
                }
                None => row,
            };
            normalize(spec, &mut row);
            check_types(&collection, spec, &row, true, &|_| true, &may_name(spec, authority, &sent, &row))?;
            // The create rule ran on the row with this id.
            if id_text(&row) != id {
                return Err(changed_id(collection));
            }
            check_relations(w.conn, &collection, spec, &row, None)?;
            // The seat check sees the row as it is stored: after the `before` hooks, which can change its role.
            if crate::seat::is_users(&collection) {
                crate::seat::check_seat(w, session.as_deref_mut(), authority, place, None, &row)?;
            }
            crate::files::refs::attach_new(w.conn, authority, &collection, spec, &row, None)?;
            let version = w.batch.deleted.version_after(w.conn, w.feed, &collection, &id)?;
            let layer = RecordLayer::push(w.conn, w.feed, &collection)?;
            finish_record(w.feed, layer.finish(insert_row(w.conn, &collection, spec, &row, w.batch.seq, version)))?;
            stored_record(w.conn, &collection, spec, &id, place.records)
        }
        Op::Update { collection, id, set } => {
            let spec = unknown(w.schema, &collection)?;
            check_row_size(&collection, &set, &|_| true)?;
            check_max_bytes(&collection, spec, &set)?;
            let sent: BTreeSet<String> = set.keys().cloned().collect();
            // A row that the user cannot read is no row, for the guards and for the answer (`visible_to`).
            let stored = visible_to(w.conn, w.schema, &collection, spec, authority, read_row(w.conn, &collection, spec, &id)?)?;
            if let Some(user) = &guard_user {
                if let Some(session) = session.as_deref_mut() {
                    run_guards(w, session, place, &mut time, &collection, Operation::Update, user, Some(&set), stored.as_ref())?;
                }
                let guarded = GuardedOp {
                    user,
                    origin: place.origin,
                    collection: &collection,
                    operation: Operation::Update,
                    values: Some(&set),
                    old: stored.as_ref(),
                };
                w.guards.check_op(&guarded)?;
            }
            let old = stored.ok_or_else(|| WriteError::NotFound { collection: collection.clone(), id: id.clone() })?;
            check_version(&collection, &id, &old, expect)?;
            let (set, new) = prepare_update(&collection, spec, &old, set)?;
            // The rules run before the hook, on the stored row and on the merged row; the table still holds
            // the old version of this row. Then the type check of `set`.
            authorize_update(w.conn, w.schema, &collection, spec, authority, &id, &old, &set, &new)?;
            check_types(&collection, spec, &set, false, &|_| true, &may_name(spec, authority, &sent, &old))?;
            let mut new = match session.as_deref_mut() {
                Some(session) => {
                    run_before_hooks(w, session, (place, hook_authority), &mut time, &collection, Operation::Update, new, Some(&old))?
                }
                None => new,
            };
            normalize(spec, &mut new);
            // The update writes what the writer sent and what a hook changed (`update_row` assigns the changed fields).
            let written = |field: &str| sent.contains(field) || old.get(field) != new.get(field);
            // What the writer may read is what the stored row shows it, not the row that is refused.
            check_types(&collection, spec, &new, true, &written, &may_name(spec, authority, &sent, &old))?;
            if id_text(&new) != id {
                return Err(changed_id(collection));
            }
            check_relations(w.conn, &collection, spec, &new, Some(&old))?;
            if crate::seat::is_users(&collection) {
                crate::seat::check_seat(w, session.as_deref_mut(), authority, place, Some(&old), &new)?;
            }
            crate::files::refs::attach_new(w.conn, authority, &collection, spec, &new, Some(&old))?;
            let layer = RecordLayer::push(w.conn, w.feed, &collection)?;
            finish_record(w.feed, layer.finish(update_row(w.conn, &collection, spec, &id, &old, &new, w.batch.seq)))?;
            stored_record(w.conn, &collection, spec, &id, place.records)
        }
        Op::Delete { collection, id } => {
            let spec = unknown(w.schema, &collection)?;
            let stored = visible_to(w.conn, w.schema, &collection, spec, authority, read_row(w.conn, &collection, spec, &id)?)?;
            if let Some(user) = &guard_user {
                if let Some(session) = session.as_deref_mut() {
                    run_guards(w, session, place, &mut time, &collection, Operation::Delete, user, None, stored.as_ref())?;
                }
                let guarded = GuardedOp {
                    user,
                    origin: place.origin,
                    collection: &collection,
                    operation: Operation::Delete,
                    values: None,
                    old: stored.as_ref(),
                };
                w.guards.check_op(&guarded)?;
            }
            let old = stored.ok_or_else(|| WriteError::NotFound { collection: collection.clone(), id: id.clone() })?;
            check_version(&collection, &id, &old, expect)?;
            // Only the named row's rule, on the stored row before the delete and before its cascades: see `Op::Delete`.
            authorize_delete(w.conn, w.schema, &collection, spec, authority, &old)?;
            // After the guards, the version check and the rule: a delete that drains is stored and not run.
            if accept_drain(w, place, &collection, &id)? {
                return Ok(None);
            }
            if let Some(session) = session {
                run_before_hooks(w, session, (place, hook_authority), &mut time, &collection, Operation::Delete, old, None)?;
            }
            let direct = null_direct_relations(w, &collection, &id)?;
            // After the statements above: the pass sees only the changes of the `DELETE`, the rows below a cascade.
            let start = w.feed.capture.recorded();
            // A `restrict` failure ends the batch here; its rollback undoes the statement's actions and the nulls above.
            let layer = RecordLayer::push(w.conn, w.feed, &collection)?;
            finish_record(w.feed, layer.finish(delete_row(w.conn, &collection, &id)))?;
            finish_record(w.feed, version_set_null_rows(w.conn, w.feed, start, w.batch.seq, direct))?;
            Ok(None)
        }
    }
}

/// The drain paths of `collection` (`Schema::drains`) whose tables are there: a collection with no table yet (not
/// migrated) has no row.
fn drain_paths(schema: &Schema, feed: &Feed<'_>, collection: &CollectionName) -> Vec<DrainPath> {
    let has_table = |name: &CollectionName| feed.columns.contains_key(name);
    schema
        .drains(collection)
        .into_iter()
        .filter(|path| has_table(&path.child) && path.via.iter().all(|(name, _)| has_table(name)))
        .collect()
}

/// The accept of a drain (`crate::drain`): true when the delete of the row `id` of `collection` would null more rows
/// of the relations with `drain: true` than one chunk. The delete is then stored in `_drains` and not run: no hook, no
/// statement of the delete. A row that `_drains` has already is not stored again. The rule, the guards and the version
/// of the delete were checked before this point; the last step of the drain runs with full authority.
///
/// Cost: for a collection with no drain path, one walk of the schema; else one count for each path, which stops at
/// one chunk plus one row.
fn accept_drain(w: &mut Writing<'_, '_>, place: &Place<'_>, collection: &CollectionName, id: &RowId) -> Result<bool, WriteError> {
    if w.draining.as_ref().is_some_and(|(draining, row)| draining == collection && row == id) {
        return Ok(false);
    }
    // The delete of a user is one transaction with its offboard (the sessions, the reassign, the steps of the packages).
    if crate::seat::is_users(collection) {
        return Ok(false);
    }
    let paths = drain_paths(w.schema, w.feed, collection);
    if paths.is_empty() {
        return Ok(false);
    }
    let chunk = w.drain_chunk.max(1);
    if crate::drain::count(w.conn, &paths, id.as_str(), chunk.saturating_add(1)).map_err(write_storage)? <= chunk {
        return Ok(false);
    }
    let now = w.clock.now_ms();
    let drain = crate::jobs::new_job_id(now, w.seed, w.next_job);
    if crate::drain::add(w.conn, &drain, (collection, id), place.origin, (now, w.batch.seq)).map_err(write_storage)? {
        w.batch.drains_added = w.batch.drains_added.saturating_add(1);
        w.drain_mark.store(true, std::sync::atomic::Ordering::SeqCst);
        tracing::info!(event = "drain_started", collection = %collection, id = %id, request_id = %place.origin.request_id, "a delete was accepted as a drain: its rows are nulled in chunks, then the row is deleted");
    }
    Ok(true)
}

/// What a step of a drain gives the writer: what it did, and the number and the origin of its commit when it made
/// one.
struct DrainRun {
    step: DrainStep,
    commit: Option<(u64, Origin)>,
}

/// Runs one step of the drain `id` (`crate::drain`), each in one transaction:
///
/// - the row of `_drains` is gone: `Deleted`, as for a row that is deleted;
/// - the schema has the collection no more, or its table is not there: the drain is removed (`Dropped`);
/// - the row is gone: the drain is removed (`Deleted`);
/// - more rows than one chunk are left: one commit nulls one chunk of the first path that has rows (`Nulled`);
/// - else one commit deletes the row as `Op::Delete` does, and removes the drain (`Deleted`).
///
/// Each commit runs the `beforeCommit` hooks of `session`, and the delete its `before` hooks, with full authority and
/// the origin of the accepted delete. A step that fails rolls back; its drain is removed (`Failed`), unless the
/// error is `storage`, `server_busy` or `read_only`, which a later step can pass: the step then gives the error, and
/// the drain stays. The storage errors of one drain are counted (`_drains.tries`): the step with the error number
/// `DRAIN_STEP_TRIES` removes the drain (`Failed`), so that an error that does not pass does not hold the later drains.
fn drain_batch(
    conn: &mut Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    tools: Tools<'_>,
    (id, at): (&str, i64),
    session: Option<&mut (dyn HookSession + 'static)>,
) -> Result<DrainRun, WriteError> {
    let done = |step| Ok(DrainRun { step, commit: None });
    let Some(waiting) = crate::drain::by_id(conn, id).map_err(write_storage)? else { return done(DrainStep::Deleted) };
    let known = CollectionName::parse(&waiting.collection)
        .ok()
        .filter(|name| schema.collections.contains_key(name) && feed.columns.contains_key(name));
    let Some(collection) = known else {
        crate::drain::remove(conn, id).map_err(write_storage)?;
        tracing::warn!(event = "drain_dropped", collection = %waiting.collection, id = %waiting.row, "the collection of a drain is not in the schema, or has no table; the drain is removed");
        return done(DrainStep::Dropped);
    };
    let row = RowId::from(waiting.row.as_str());
    // A row that another write deleted after the accept (a later delete with at most one chunk left, a cascade from
    // its parent) is done, also when a row with its id is there again: that is a new row, which no one asked to delete.
    let gone = read_row(conn, &collection, unknown(schema, &collection)?, &row)?.is_none()
        || crate::drain::deleted_since(conn, &collection, row.as_str(), waiting.seq).map_err(write_storage)?;
    if gone {
        crate::drain::remove(conn, id).map_err(write_storage)?;
        tracing::info!(event = "drain_done", collection = %collection, id = %row, "another write deleted the row of a drain; the drain is done");
        return done(DrainStep::Deleted);
    }
    let origin = crate::drain::step_origin(waiting.origin.as_deref());
    let paths = drain_paths(schema, feed, &collection);
    let chunk = tools.drain_chunk.max(1);
    let left = crate::drain::count(conn, &paths, row.as_str(), chunk.saturating_add(1)).map_err(write_storage)?;
    let work = if left > chunk { DrainWork::Null(&paths) } else { DrainWork::Delete(id) };
    match drain_transaction(conn, schema, feed, tools, (work, &collection, &row), (&origin, at), session) {
        Ok((step, seq)) => {
            match &step {
                DrainStep::Nulled { rows } => {
                    tracing::debug!(event = "drain_step", collection = %collection, id = %row, rows, seq, "a drain step nulled one chunk");
                }
                _ => {
                    tracing::info!(event = "drain_done", collection = %collection, id = %row, seq, "the last step of a drain deleted the row");
                }
            }
            Ok(DrainRun { step, commit: Some((seq, origin)) })
        }
        Err(error @ (WriteError::Busy | WriteError::ReadOnly)) => Err(error),
        // A storage error can pass, so the drain stays; one that comes at each step must not hold the later drains.
        // When the count itself fails, the storage is not usable now: the drain stays.
        Err(error @ WriteError::Storage(_))
            if !crate::drain::tried(conn, id).is_ok_and(|tries| tries >= crate::drain::DRAIN_STEP_TRIES) =>
        {
            Err(error)
        }
        Err(error) => {
            // The transaction of the step rolled back at its drop.
            crate::drain::remove(conn, id).map_err(write_storage)?;
            tracing::error!(event = "drain_failed", collection = %collection, id = %row, code = error.code(), error = %error, "a drain step failed; the drain is removed, the row stays, and the rows that earlier steps nulled stay null");
            done(DrainStep::Failed { code: error.code().to_string() })
        }
    }
}

/// The work of the transaction of a drain step.
#[derive(Clone, Copy)]
enum DrainWork<'a> {
    /// Null one chunk of the first of these paths that has rows.
    Null(&'a [DrainPath]),
    /// Delete the row, and remove the drain with this id.
    Delete(&'a str),
}

/// The transaction of one drain step for the row `row` of `collection`: the work, the `beforeCommit` hooks, and the
/// commit (`finish_batch`), as `write_batch` for a write with full authority. Returns the step and the number of its
/// commit.
fn drain_transaction(
    conn: &mut Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    tools: Tools<'_>,
    (work, collection, row): (DrainWork<'_>, &CollectionName, &RowId),
    (origin, at): (&Origin, i64),
    mut session: Option<&mut (dyn HookSession + 'static)>,
) -> Result<(DrainStep, u64), WriteError> {
    let (tx, seq) = match begin_batch(conn, None)? {
        Begun::Open(tx, seq) => (tx, seq),
        // A batch with no key is never a replay.
        Begun::Replayed(_) => return Err(WriteError::Storage("a drain step with no key was taken as a replay".into())),
    };
    let mut w = tools.writing(&tx, schema, feed, Batch::new(seq), None);
    let step = match work {
        DrainWork::Null(paths) => {
            let limit = i64::try_from(tools.drain_chunk.max(1)).unwrap_or(i64::MAX);
            let mut rows = 0_usize;
            for path in paths {
                // A record write of the child's table, as `null_direct_relations`.
                let layer = RecordLayer::push(w.conn, w.feed, &path.child)?;
                let done = w
                    .conn
                    .execute(&crate::drain::null_statement(path), rusqlite::params![seq, row.as_str(), limit])
                    .map_err(|e| sqlite_error(&path.child, row, None, Statement::Update, e));
                rows = finish_record(w.feed, layer.finish(done))?;
                if rows > 0 {
                    break;
                }
            }
            if rows == 0 {
                return Err(WriteError::Storage(format!("collection \"{collection}\", id \"{row}\": a drain step found no row to null")));
            }
            DrainStep::Nulled { rows }
        }
        DrainWork::Delete(_) => {
            w.draining = Some((collection.clone(), row.clone()));
            let place = Place { origin, outer: None, chain: &[], guards_in_tx: false, records: false };
            let current: Option<&mut dyn HookSession> = match session.as_mut() {
                Some(session) => Some(&mut **session),
                None => None,
            };
            apply(&mut w, current, &Authority::Full, &place, Op::Delete { collection: collection.clone(), id: row.clone() }, None)?;
            DrainStep::Deleted
        }
    };
    let mut failure = w.batch.fatal.clone().or_else(|| transaction_gone(&tx));
    if failure.is_none() && has_net_change(feed) {
        let current: Option<&mut dyn HookSession> = match session.as_mut() {
            Some(session) => Some(&mut **session),
            None => None,
        };
        failure = run_before_commit(&mut w, current, origin, HookAuthority::Full).err();
    }
    let Writing { batch, .. } = w;
    log_slow(&batch.clock, &tools.limits, origin);
    if let Some(error) = failure.or_else(|| batch.fatal.clone()).or_else(|| transaction_gone(&tx)) {
        return Err(error);
    }
    if let DrainWork::Delete(id) = work {
        crate::drain::remove(&tx, id).map_err(write_storage)?;
    }
    let actor = AuditActor::of(origin);
    let audit = tools.audit(schema, &actor).with_jobs(batch.jobs_added).with_events(&batch.events);
    let seq = finish_batch(tx, feed, batch.seq, at, None, StoredAnswer::default(), None, None, audit, origin, HookAuthority::Full)?;
    Ok((step, seq))
}

/// The result of a record statement: `write_too_large` when its changes put the transaction over the cap, before the
/// error of the statement itself.
fn finish_record<T>(feed: &Feed<'_>, done: Result<T, WriteError>) -> Result<T, WriteError> {
    feed.capture.check()?;
    done
}

/// The version check of `Database::write_checked`: `old` is the stored row that the authority can see, so a row that is gone
/// or hidden was `not_found` before this point and gives no answer about its version.
fn check_version(collection: &CollectionName, id: &RowId, old: &Row, expect: Option<i64>) -> Result<(), WriteError> {
    match expect {
        Some(want) if old.get("_version") != Some(&Value::Int(want)) => {
            Err(WriteError::Stale { collection: collection.clone(), id: id.clone() })
        }
        _ => Ok(()),
    }
}

/// The stored record `id` after its statement, when the caller wants it.
fn stored_record(
    conn: &Connection,
    collection: &CollectionName,
    spec: &Collection,
    id: &RowId,
    wanted: bool,
) -> Result<Option<Row>, WriteError> {
    if !wanted {
        return Ok(None);
    }
    read_row(conn, collection, spec, id)?
        .map(Some)
        .ok_or_else(|| WriteError::Storage(format!("collection \"{collection}\": the row \"{id}\" is not there after its statement")))
}

/// The deadline of the seat hooks of an op (`crate::seat`), read before their first call: for a nested write the
/// deadline of the hook that made it. Else as `op_deadline` at the first call of an op, with the record limit named
/// `Limit::Seat`: the CPU budget is the smaller of the record limit and the rest of the transaction limit for hooks; the
/// wall end is the earliest of the rest of the wall limit for hooks and in an explicit transaction the end of
/// `db.transaction`. The seat hooks of the op share the CPU budget: the caller takes the CPU time of each call from it.
pub(crate) fn seat_deadline(w: &Writing<'_, '_>, place: &Place<'_>) -> Deadline {
    if let Some(outer) = place.outer {
        return outer;
    }
    let seat = (w.limits.record, Limit::Seat);
    let transaction = (w.limits.transaction.saturating_sub(w.batch.clock.used), Limit::Transaction);
    Deadline { cpu: Some(least(seat, transaction)), ..hook_wall_end(w) }
}

/// The time of the hooks and guards of one op: the wall end, set at its first call, and the CPU time of its calls so
/// far.
#[derive(Default)]
struct OpTime {
    wall: Option<Deadline>,
    cpu: Duration,
}

/// The deadline of the next hook call of an op: for a nested write the deadline of the hook that made it. Else the CPU
/// budget is the smaller of the rest of the record limit (less the CPU time of the op's calls so far) and the rest of
/// the transaction limit for hooks, both read again before each call; and the wall end, set at the op's first call, is
/// the earliest of the rest of the wall limit for hooks and in an explicit transaction the end of `db.transaction`
/// (spec section 8.7). On a tie the earlier limit of each list names the time-out.
fn op_deadline(w: &Writing<'_, '_>, place: &Place<'_>, time: &mut OpTime) -> Deadline {
    if let Some(outer) = place.outer {
        return outer;
    }
    let wall = *time.wall.get_or_insert_with(|| hook_wall_end(w));
    let record = (w.limits.record.saturating_sub(time.cpu), Limit::Record);
    let transaction = (w.limits.transaction.saturating_sub(w.batch.clock.used), Limit::Transaction);
    Deadline { cpu: Some(least(record, transaction)), ..wall }
}

/// Runs the `before` hooks of `collection` and `operation`, in registration order: each gets the record as the
/// hook before it left it. A create or update hook answers the record; a delete hook answers `Done`. The first
/// error stops the rest. Returns the record as the last hook left it. `authority` is how the op runs, which each hook
/// gets in its context.
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the hook call; a struct would only rename them")]
fn run_before_hooks(
    w: &mut Writing<'_, '_>,
    session: &mut dyn HookSession,
    (place, authority): (&Place<'_>, HookAuthority),
    time: &mut OpTime,
    collection: &CollectionName,
    operation: Operation,
    mut record: Row,
    old: Option<&Row>,
) -> Result<Row, WriteError> {
    let Some(indexes) = session.table().before.get(&(collection.clone(), operation)).cloned() else { return Ok(record) };
    for index in indexes {
        let input = HookInput::Before { record: record.clone(), old: old.cloned() };
        let call = HookCall {
            kind: HookKind::Before,
            index,
            collection: collection.clone(),
            operation: Some(operation),
            input,
            origin: place.origin.clone(),
            authority,
        };
        let deadline = op_deadline(w, place, time);
        let (reply, cpu) = call_hook(w, session, call, deadline, place)?;
        time.cpu = time.cpu.saturating_add(cpu);
        match (operation, reply) {
            (_, HookReply::Counts(_)) => return Err(wrong_reply(collection, operation, "a before hook returned counts")),
            (Operation::Delete, HookReply::Done) => {}
            (Operation::Delete, HookReply::Record(_)) => {
                return Err(wrong_reply(collection, operation, "a delete hook returned a record; it can only reject"));
            }
            (_, HookReply::Record(changed)) => record = changed,
            (_, HookReply::Done) => return Err(wrong_reply(collection, operation, "a create or update hook returned no record")),
        }
    }
    Ok(record)
}

/// Runs the guards of `collection` and `operation` inside the transaction, in registration order, for `user`.
/// Their CPU time counts in the record limit of the op, and they share its wall end. A guard answers `Done`.
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the guard call; a struct would only rename them")]
fn run_guards(
    w: &mut Writing<'_, '_>,
    session: &mut dyn HookSession,
    place: &Place<'_>,
    time: &mut OpTime,
    collection: &CollectionName,
    operation: Operation,
    user: &User,
    values: Option<&Row>,
    old: Option<&Row>,
) -> Result<(), WriteError> {
    let Some(indexes) = session.table().guard.get(&(collection.clone(), operation)).cloned() else { return Ok(()) };
    for index in indexes {
        let input = HookInput::Guard { user: user.clone(), values: values.cloned(), old: old.cloned() };
        let call = HookCall {
            kind: HookKind::Guard,
            index,
            collection: collection.clone(),
            operation: Some(operation),
            input,
            origin: place.origin.clone(),
            // A guard runs only for a user's op.
            authority: HookAuthority::User,
        };
        let deadline = op_deadline(w, place, time);
        let (reply, cpu) = call_hook(w, session, call, deadline, place)?;
        time.cpu = time.cpu.saturating_add(cpu);
        if reply != HookReply::Done {
            return Err(wrong_reply(collection, operation, "a guard returned a value; it can only reject"));
        }
    }
    Ok(())
}

fn wrong_reply(collection: &CollectionName, operation: Operation, what: &str) -> WriteError {
    tracing::error!(collection = %collection, operation = operation.as_str(), "{what}");
    WriteError::ServerError(format!("collection \"{collection}\", {}: {what}", operation.as_str()))
}

/// Sends one hook call to the session and waits for its result, while the session sends the hook's database
/// requests to a [`TxScope`]. A panic in the session fails only this batch. The CPU time of an outermost call (as
/// the session reports it) and its wall time count in the hook time of the transaction. After the call, an error
/// that a nested write left in `Batch::fatal` fails the op, whatever the hook answered. Returns the reply and the CPU
/// time of the call.
pub(crate) fn call_hook(
    w: &mut Writing<'_, '_>,
    session: &mut dyn HookSession,
    call: HookCall,
    deadline: Deadline,
    place: &Place<'_>,
) -> Result<(HookReply, Duration), WriteError> {
    let (collection, kind) = (call.collection.clone(), call.kind);
    let mut chain = place.chain.to_vec();
    chain.push(collection.clone());
    // A guard's database handle is the caller's view, with no write (spec section 9.1).
    let guard = match (&call.kind, &call.input) {
        (HookKind::Guard, HookInput::Guard { user, .. }) => Some(user.clone()),
        _ => None,
    };
    let started = w.timer.now();
    // A limit that is used up ends the op before the call: a session that answers at once must not let the hooks of
    // a batch go on past a CPU limit, the wall limit for hooks, or the end of `db.transaction`.
    let used_up = match deadline.cpu {
        Some((cpu, limit)) if cpu.is_zero() => Some(limit),
        _ => (started >= deadline.at).then_some(deadline.limit),
    };
    if let Some(limit) = used_up {
        tracing::error!(event = "hook_timeout", request_id = %place.origin.request_id, collection = %collection, kind = kind.as_str(), limit = limit.as_str(), "the time of a hook was used up before its call; its batch fails");
        return Err(WriteError::HookTimeout { limit, op: OpKind::Write });
    }
    let result = {
        let mut scope = TxScope::for_hook(&mut *w, &call.origin, deadline, chain, guard);
        std::panic::catch_unwind(AssertUnwindSafe(|| session.call(call, &mut scope, deadline.hook())))
    };
    let wall = w.timer.now().saturating_duration_since(started);
    // A session that panicked reports no CPU time: its wall time counts instead (fail closed).
    let cpu = result.as_ref().map_or(wall, |outcome| outcome.cpu);
    if place.outer.is_none() {
        w.batch.clock.used = w.batch.clock.used.saturating_add(cpu);
        w.batch.clock.wall = w.batch.clock.wall.saturating_add(wall);
    }
    w.batch.clock.calls += 1;
    w.batch.clock.collections.insert(collection.clone());
    let outcome = match result.map(|outcome| outcome.reply) {
        Ok(Ok(reply)) => Ok((reply, cpu)),
        Ok(Err(error)) => {
            let thrown = error.thrown();
            let error = write_error(error, deadline.limits(), &collection);
            match (&error, thrown) {
                // A fatal `hook_timeout` of a nested request was logged where it was found (one event for one stop);
                // the call fails with it below.
                (WriteError::HookTimeout { .. }, _) if matches!(w.batch.fatal, Some(WriteError::HookTimeout { .. })) => {}
                (WriteError::HookTimeout { limit, .. }, _) => {
                    tracing::error!(event = "hook_timeout", request_id = %place.origin.request_id, collection = %collection, kind = kind.as_str(), limit = limit.as_str(), "a hook did not end in time; its batch fails");
                }
                // A throw with a stack: the stack is the field `stack` of the event (spec 12.3).
                (WriteError::ServerError(_), Some((message, stack))) => {
                    tracing::error!(event = "hook_failed", request_id = %place.origin.request_id, collection = %collection, kind = kind.as_str(), detail = %message, stack = %stack, "a hook failed; its batch fails");
                }
                (WriteError::ServerError(detail), None) => {
                    tracing::error!(event = "hook_failed", request_id = %place.origin.request_id, collection = %collection, kind = kind.as_str(), detail = %detail, "a hook failed; its batch fails");
                }
                _ => {}
            }
            Err(error)
        }
        Err(payload) => {
            let message = panic_message(payload);
            tracing::error!(collection = %collection, kind = kind.as_str(), panic = %message, "a hook session panicked; its batch fails");
            Err(WriteError::ServerError(format!("the hook session panicked: {message}")))
        }
    };
    // The fatal error of a nested write is the cause, also when the hook threw something else after it (the error
    // of its database call again, or another error).
    match &w.batch.fatal {
        Some(fatal) => Err(fatal.clone()),
        None => outcome,
    }
}

/// The deadline of the next offboard hook of a user delete (ruling F3): the CPU budget is the rest of the transaction
/// limit for hooks; the wall end is the rest of the wall limit for hooks.
pub(crate) fn offboard_deadline(w: &Writing<'_, '_>) -> Deadline {
    let transaction = (w.limits.transaction.saturating_sub(w.batch.clock.used), Limit::Transaction);
    Deadline { cpu: Some(transaction), ..hook_wall_end(w) }
}

/// The deadline of the next `beforeCommit` hook of a collection whose hooks used `used` CPU time so far: the CPU budget
/// is the smaller of the rest of the commit limit and the rest of the transaction limit for hooks; the wall end is the
/// earliest of the rest of the wall limit for hooks and in an explicit transaction the end of `db.transaction` (spec
/// section 8.7). On a tie the earlier limit of each list names it.
fn commit_deadline(w: &Writing<'_, '_>, used: Duration) -> Deadline {
    let commit = (w.limits.commit.saturating_sub(used), Limit::Commit);
    let transaction = (w.limits.transaction.saturating_sub(w.batch.clock.used), Limit::Transaction);
    Deadline { cpu: Some(least(commit, transaction)), ..hook_wall_end(w) }
}

/// One turn of the walk of the `beforeCommit` hooks: the collection of the hook, and the number of its changes by
/// record writes at the end of the turn.
struct Turn {
    collection: CollectionName,
    count: usize,
}

/// The late-change error: `late` had its turn before `by` changed its collection (spec section 9.3). The detail goes
/// to the log and to `ServerError`; the client gets the fixed message of `server_error`.
fn late_change(origin: &Origin, late: &CollectionName, by: &CollectionName) -> WriteError {
    let mut detail = format!(
        "a beforeCommit hook of \"{by}\" changed \"{late}\" after the beforeCommit hook of \"{late}\" had its turn; register the hook of {late} after the hook of {by}"
    );
    if late == by {
        detail.push_str(" (two hooks of one collection: register the hook that writes first, or merge the two hooks)");
    }
    tracing::error!(event = "before_commit_late_change", request_id = %origin.request_id, hook = %late, by = %by, detail = %detail, "a beforeCommit hook changed a collection whose hook had its turn; the transaction fails");
    WriteError::ServerError(detail)
}

/// Runs the `beforeCommit` hooks of the transaction, before `finish_batch` (spec section 9.3). The walk goes one
/// time through `HookTable::before_commit`, in registration order. At a hook's turn, the hook runs when its
/// collection has record changes so far, with all of them; so no hook runs twice. The hooks of one collection share
/// the commit limit, and their time counts in the transaction limit for hooks. A write of a hook runs in the
/// transaction, with its own guards and `before` hooks under the deadline of the hook. After each call a fatal
/// error, a transaction that SQLite ended, and a change to the collection of a hook that had its turn (a late
/// change) fail the transaction. A hook's writes to its own collection during its own run are not late; they are
/// late for an earlier hook of the same collection, which had its turn and would miss them.
///
/// With no session or no `beforeCommit` hook it does nothing. The walk itself reads only the capture: it runs no
/// statement. `authority` is that of the write or the explicit transaction at depth 0 that began the transaction: one
/// value for each transaction, which each hook gets in its context.
pub(crate) fn run_before_commit(
    w: &mut Writing<'_, '_>,
    session: Option<&mut dyn HookSession>,
    origin: &Origin,
    authority: HookAuthority,
) -> Result<(), WriteError> {
    let Some(session) = session else { return Ok(()) };
    if session.table().before_commit.is_empty() {
        return Ok(());
    }
    let hooks = session.table().before_commit.clone();
    if let Some(error) = w.batch.fatal.clone().or_else(|| transaction_gone(w.conn)) {
        return Err(error);
    }
    let place = Place { origin, outer: None, chain: &[], guards_in_tx: false, records: false };
    let mut used: BTreeMap<CollectionName, Duration> = BTreeMap::new();
    let mut turns: Vec<Turn> = Vec::new();
    for (index, collection) in hooks {
        let changes = record_changes(w.feed, w.schema, &collection)?;
        if !changes.is_empty() {
            let deadline = commit_deadline(w, used.get(&collection).copied().unwrap_or_default());
            let call = HookCall {
                kind: HookKind::BeforeCommit,
                index,
                collection: collection.clone(),
                operation: None,
                input: HookInput::BeforeCommit { changes },
                origin: origin.clone(),
                authority,
            };
            let (reply, cpu) = call_hook(w, session, call, deadline, &place)?;
            let total = used.entry(collection.clone()).or_default();
            *total = total.saturating_add(cpu);
            if reply != HookReply::Done {
                tracing::error!(collection = %collection, "a beforeCommit hook returned a value; it can only write through its transaction or reject");
                return Err(WriteError::ServerError(format!("collection \"{collection}\", beforeCommit: a hook returned a value")));
            }
            if let Some(gone) = transaction_gone(w.conn) {
                return Err(gone);
            }
            // Each earlier turn is a hook that would miss a change of its collection now, also an earlier hook of this
            // hook's own collection. This hook's own turn is not in `turns` yet: its writes to its own collection
            // during its run are not late.
            let now = |name: &CollectionName| w.feed.capture.count_by_record(&name.table());
            if let Some(late) = turns.iter().find(|turn| now(&turn.collection) != turn.count) {
                return Err(late_change(origin, &late.collection, &collection));
            }
        }
        let count = w.feed.capture.count_by_record(&collection.table());
        turns.push(Turn { collection, count });
    }
    Ok(())
}

/// One write batch for the writer: who writes, what, at which time, and under which key.
struct Run<'a> {
    authority: &'a Authority,
    origin: &'a Origin,
    ops: Vec<Op>,
    /// The `_version` that the caller read for each op: empty (no check) or one item for each op.
    expect: &'a [Option<i64>],
    /// The rows that the guards read before the transaction (`WriteCommand::read`), checked before the first op.
    read: &'a [crate::GuardedVersion],
    /// The time in milliseconds, for tombstones and for the stored key.
    at: i64,
    /// The write key, for a keyed write.
    key: Option<&'a Keyed>,
    /// Read the stored record of each insert and update for the caller.
    records: bool,
    /// The claim of a write of a call (`WriteClaim`): checked at the commit step.
    claim: Option<&'a WriteClaim>,
    /// The mark of an impersonation session's batch, with the marks table: one row of it in the transaction.
    mark: Option<MarkRow<'a>>,
    /// The statements that run after the ops and the `beforeCommit` hooks, in the same transaction.
    also: Option<AlsoSlot>,
    /// The events of the commit: each joins the batch after the ops (`Batch::add_event`).
    events: Vec<crate::audit::AuditEvent>,
    /// The session of the seat check when the write has no session of its own (`crate::seat`).
    seat: crate::seat::SeatSlot,
}

/// The key of a keyed write: a key is scoped to a user, and the hash of the payload is stored with it.
pub(crate) struct Keyed {
    user: User,
    key: WriteKey,
    hash: PayloadHash,
    /// `Some` when the commit replaces the stored key (`JobWriteKey::Replace`): the writer does not take it as a replay.
    pub(crate) replace: Option<Replaced>,
}

/// What a commit that replaces a job key does besides.
pub(crate) struct Replaced {
    /// The ids that the new key stores (`JobWriteKey::Replace::ids`).
    ids: Vec<(String, String)>,
    /// The stale keys that it removes: those above this key, up to the last key of the job, with no number above this.
    cut: Option<(WriteKey, WriteKey, u64)>,
}

impl Keyed {
    /// The key of a job write (plan 2, Task 2B) with the payload hash `hash`: the user is the empty text, which no user
    /// id can be, so a job key is never a client key.
    fn job(key: &JobWriteKey, hash: PayloadHash) -> Keyed {
        let replace = match key {
            JobWriteKey::Replace { job, ids, cut, .. } => {
                Some(Replaced { ids: ids.clone(), cut: cut.map(|cut| (place_key(job, cut.place), place_key(job, u32::MAX), cut.since)) })
            }
            JobWriteKey::Order { .. } | JobWriteKey::Own { .. } => None,
        };
        Keyed { user: User::server("".into(), String::new()), key: key.stored(), hash, replace }
    }

    /// The key of a record write of a job run: an own key is checked by the key only (`own_key_hash`); an order number
    /// by the authority and the ops of the write (`job_write_hash`).
    pub(crate) fn job_write(key: &JobWriteKey, authority: &Authority, ops: &[Op]) -> Keyed {
        let hash = match key {
            JobWriteKey::Own { .. } => own_key_hash(),
            JobWriteKey::Order { .. } => job_write_hash(authority, ops),
            JobWriteKey::Replace { written, .. } => *written,
        };
        Keyed::job(key, hash)
    }

    /// The key of a `db.transaction` of a job run: an own key is checked by the key only; an order number by the hash
    /// `writes` of what the transaction wrote (`crate::job_tx`; G130).
    pub(crate) fn job_transaction(key: &JobWriteKey, writes: PayloadHash) -> Keyed {
        let hash = match key {
            JobWriteKey::Own { .. } => own_key_hash(),
            JobWriteKey::Order { .. } | JobWriteKey::Replace { .. } => writes,
        };
        Keyed::job(key, hash)
    }

    /// The key of the events of a job run outside a transaction: an own key is checked by the key only; an order number
    /// by the events (`job_events_hash`), so that a record write or another event at its place is another write.
    pub(crate) fn job_events(key: &JobWriteKey, events: &[crate::audit::AuditEvent]) -> Keyed {
        let hash = match key {
            JobWriteKey::Own { .. } => own_key_hash(),
            JobWriteKey::Order { .. } => crate::write_key::job_events_hash(events),
            JobWriteKey::Replace { written, .. } => *written,
        };
        Keyed::job(key, hash)
    }

    /// True for the key of a job write.
    fn is_job(&self) -> bool {
        self.user.id.as_str().is_empty()
    }
}

/// The stored answer of `keyed`, read on `conn` (the open transaction of the writer): `None` when the key is not
/// stored; else the stored number, or the stored refusal (`KeyReused` for another payload).
pub(crate) fn stored_key(conn: &Connection, keyed: &Keyed) -> Result<Option<Result<u64, WriteError>>, WriteError> {
    let Some(stored) = lookup_key(conn, &keyed.user, &keyed.key)? else {
        return Ok(None);
    };
    Ok(Some(match replay(stored, &keyed.hash) {
        Ok(Applied::Replayed(seq) | Applied::Committed(seq) | Applied::Unchanged(seq)) => Ok(seq),
        Err(error) => Err(error),
    }))
}

/// What the key of a `db.transaction` of a job run at an order number holds, read on the writer.
pub(crate) struct StoredTransaction {
    /// What the run that committed it created and deleted.
    pub(crate) touched: Touched,
    /// The JSON text of the result of its callback (`null` for none).
    pub(crate) result: String,
    /// A transaction with no write: it stores no answer, and a run again is as the first one.
    pub(crate) fresh: bool,
}

/// The [`StoredTransaction`] of the key `key`: `None` when the key is not stored.
pub(crate) fn stored_transaction_on(conn: &Connection, key: &JobWriteKey) -> Result<Option<StoredTransaction>, WriteError> {
    let keyed = Keyed::job_transaction(key, PayloadHash::default());
    let Some(stored) = lookup_key(conn, &keyed.user, &keyed.key)? else { return Ok(None) };
    let touched = Touched::parse(stored_created(conn, &keyed)?);
    let fresh = stored.seq.is_some() && stored.answer.is_none() && crate::job_tx::is_transaction_hash(&stored.hash);
    Ok(Some(StoredTransaction { touched, result: stored.answer.unwrap_or_else(|| "null".to_string()), fresh }))
}

/// `_writes.created` of the stored key `keyed`: empty when it stores none.
fn stored_created(conn: &Connection, keyed: &Keyed) -> Result<Vec<(String, String)>, WriteError> {
    let text: Option<Option<String>> = conn
        .query_row("SELECT created FROM _writes WHERE user = ?1 AND key = ?2", [keyed.user.id.as_str(), keyed.key.as_str()], |r| r.get(0))
        .optional()
        .map_err(write_storage)?;
    text.flatten().map_or_else(
        || Ok(Vec::new()),
        |text| {
            ferrobase_json::from_str(&text)
                .map_err(|error| write_storage(format!("the stored creates of a job write key do not parse: {error}")))
        },
    )
}

/// Removes the stored key that `keyed` replaces (`JobWriteKey::Replace`), in the transaction of the commit that stores
/// the new one, and gives the new `_writes.created` (`replaced_list`): what both hold, so that the rows of the run stay
/// its rows (`job_answers_hold`), and the ids of the new write. The stale keys above (`Replaced::cut`) go in the same
/// transaction, and their creates come into this one.
fn replace_key(conn: &Connection, keyed: &Keyed, replaced: &Replaced, stored: StoredAnswer<'_>) -> Result<String, WriteError> {
    let mut created = stored_created(conn, keyed)?;
    if let Some(stale) = &replaced.cut {
        created.extend(remove_stale_keys(conn, keyed, stale)?);
    }
    if let Some(new) = stored.created {
        let new: Vec<(String, String)> =
            ferrobase_json::from_str(new).map_err(|error| write_storage(format!("the creates of a job write key: {error}")))?;
        created.extend(new);
    }
    conn.execute("DELETE FROM _writes WHERE user = ?1 AND key = ?2", [keyed.user.id.as_str(), keyed.key.as_str()])
        .map_err(write_storage)?;
    let created = serde_json::to_string(&replaced_list(created, &replaced.ids))
        .map_err(|error| write_storage(format!("the creates of a job write key: {error}")))?;
    check_answer_size(stored.answer, Some(&created))?;
    Ok(created)
}

/// Removes the keys of a job above the place `above`, up to `last`, that have no number above `since` (an earlier run
/// stored them), but not the key of `keyed`; gives their `_writes.created`.
fn remove_stale_keys(
    conn: &Connection,
    keyed: &Keyed,
    (above, last, since): &(WriteKey, WriteKey, u64),
) -> Result<Vec<(String, String)>, WriteError> {
    let since = i64::try_from(*since).map_err(write_storage)?;
    // The length keeps out the keys of a job whose id starts with this id and `-`.
    let mut statement = conn
        .prepare(
            "DELETE FROM _writes WHERE user = ?1 AND key > ?2 AND key <= ?3 AND length(key) = length(?2) AND key <> ?4 \
             AND (seq IS NULL OR seq <= ?5) RETURNING created",
        )
        .map_err(write_storage)?;
    let removed = statement
        .query_map(rusqlite::params![keyed.user.id.as_str(), above.as_str(), last.as_str(), keyed.key.as_str(), since], |row| {
            row.get::<_, Option<String>>(0)
        })
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(write_storage)?;
    let mut created = Vec::new();
    for text in removed.into_iter().flatten() {
        let list: Vec<(String, String)> = ferrobase_json::from_str(&text)
            .map_err(|error| write_storage(format!("the stored creates of a job write key do not parse: {error}")))?;
        // Only the creates move: the deletes and the ids of a removed place are of that place.
        created.extend(Touched::parse(list).created);
    }
    Ok(created)
}

/// `store_refusal` of the key `keyed`.
pub(crate) fn store_keyed_refusal(conn: &mut Connection, keyed: &Keyed, at: i64, error: &WriteError) {
    store_refusal(conn, &keyed.user, &keyed.key, &keyed.hash, at, error);
}

/// How a batch ended.
pub(crate) enum Applied {
    /// The batch committed as this number.
    Committed(u64),
    /// The key had the same payload before: this is the stored number, and nothing ran.
    Replayed(u64),
    /// The batch left no net change (`has_net_change`): it rolled back, as an empty batch, and this is the current
    /// number. The writer then stores the key with this number (`store_unchanged`), outside the rolled-back
    /// transaction.
    Unchanged(u64),
}

/// What `_writes` holds for a key.
struct StoredWrite {
    hash: Vec<u8>,
    seq: Option<i64>,
    code: Option<String>,
    message: Option<String>,
    field: Option<String>,
    reason: Option<String>,
    /// The answer of a job key, as JSON text: the records of a record write, or the result of a transaction's callback.
    answer: Option<String>,
}

fn lookup_key(conn: &Connection, user: &User, key: &WriteKey) -> Result<Option<StoredWrite>, WriteError> {
    conn.query_row(
        "SELECT hash, seq, code, message, field, reason, answer FROM _writes WHERE user = ?1 AND key = ?2",
        [user.id.as_str(), key.as_str()],
        |r| {
            Ok(StoredWrite {
                hash: r.get(0)?,
                seq: r.get(1)?,
                code: r.get(2)?,
                message: r.get(3)?,
                field: r.get(4)?,
                reason: r.get(5)?,
                answer: r.get(6)?,
            })
        },
    )
    .optional()
    .map_err(write_storage)
}

/// The answer that a stored key gives: the stored number, or the stored refusal; or `KeyReused` when the
/// payload differs. The row says `seq` or a code; a row with neither is damaged and is a storage error.
fn replay(stored: StoredWrite, hash: &PayloadHash) -> Result<Applied, WriteError> {
    if stored.hash.as_slice() != hash.as_slice() {
        return Err(WriteError::KeyReused);
    }
    match (stored.seq, stored.code) {
        (Some(seq), _) => u64::try_from(seq)
            .map(Applied::Replayed)
            .map_err(|e| write_storage(format!("the stored sequence number {seq} is out of range: {e}"))),
        (None, Some(code)) => {
            let code = STORED_CODES.iter().find(|known| **known == code).copied().unwrap_or("storage");
            Err(WriteError::Stored { code, message: stored.message.unwrap_or_default(), field: stored.field, reason: stored.reason })
        }
        (None, None) => Err(WriteError::Storage("a stored write key has neither a sequence number nor a refusal".into())),
    }
}

/// What `begin_batch` gives: the open transaction and the batch's sequence number, or the answer of a key that
/// was used before.
pub(crate) enum Begun<'c> {
    Open(rusqlite::Transaction<'c>, i64),
    Replayed(Applied),
}

/// Opens the transaction of a batch, looks its key up in it, and reads the batch's sequence number.
///
/// The writer is the only writer and the transaction is `IMMEDIATE`, so the number that it reads
/// before the first op is the number that it stores at the end: each row that the batch changes gets
/// it in `_seq`, and each row that it deletes a tombstone with it (`stamp`). A keyed batch looks its key up
/// in the same transaction: a repeat runs nothing, no hook either.
pub(crate) fn begin_batch<'c>(conn: &'c mut Connection, key: Option<&Keyed>) -> Result<Begun<'c>, WriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(write_storage)?;
    // A refused write of `audit` before this transaction (a closure of the writer) is not of this write.
    crate::audit::clear_refusal();
    if let Some(Keyed { user, key, hash, replace: None }) = key
        && let Some(stored) = lookup_key(&tx, user, key)?
    {
        return replay(stored, hash).map(Begun::Replayed);
    }
    let seq: i64 = tx.query_row("SELECT value + 1 FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).map_err(write_storage)?;
    Ok(Begun::Open(tx, seq))
}

/// Runs the whole batch in one transaction, as the commit with the next sequence number: `begin_batch`, `apply`
/// for each op, `run_before_commit`, `finish_batch`. The transaction rolls back when it is dropped without a commit,
/// so a refused op, a failed hook, a time-out and a panic in the session leave nothing. Returns how the batch ended and the
/// stored record of each insert and update (when `run.records`).
fn write_batch(
    conn: &mut Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    tools: Tools<'_>,
    run: Run<'_>,
    mut session: Option<&mut (dyn HookSession + 'static)>,
) -> Result<(Applied, Vec<Row>), WriteError> {
    let Run { authority, origin, ops, expect, read, at, key, records: wanted, claim, mark, also, events, seat } = run;
    let limits = tools.limits;
    // A job write that committed before (plan 2, Task 2B): the answer is the records as they were at its commit, which
    // the key stores, so that a run again sees what the first run saw, also when a record changed or went later. The
    // writer is the only writer, so the key that this read finds is the key that `begin_batch` finds. A client key
    // gives the number only (`begin_batch`). A write that asks for no record gets none, whatever the key stores
    // (ruling R19): `records` is not in the hash of the key, so a run again can ask other than the first run.
    if let Some(keyed) = key.filter(|keyed| keyed.is_job() && keyed.replace.is_none())
        && let Some(stored) = lookup_key(conn, &keyed.user, &keyed.key)?
    {
        let records = stored.answer.clone();
        let seq = match replay(stored, &keyed.hash)? {
            Applied::Replayed(seq) | Applied::Committed(seq) | Applied::Unchanged(seq) => seq,
        };
        let records = if wanted { stored_answer_records(records.as_deref())? } else { Vec::new() };
        return Ok((Applied::Replayed(seq), records));
    }
    let (tx, seq) = match begin_batch(conn, key)? {
        Begun::Open(tx, seq) => (tx, seq),
        Begun::Replayed(applied) => return Ok((applied, Vec::new())),
    };
    // After the key lookup (a twin that committed gets its stored answer) and before the first op (a `before` hook of
    // an op can change the row of a later op): each row that the guards read has the version that they read.
    crate::write_guard::check_guard_read(&tx, schema, authority, read)?;
    let also = take_also(also);
    let mut w = tools.writing(&tx, schema, feed, Batch::new(seq), None);
    w.seat = seat;
    let place = Place { origin, outer: None, chain: &[], guards_in_tx: false, records: wanted };
    // Each stored record with its collection, so that a batch with no net change can read it again after its rollback.
    let mut records: Vec<(CollectionName, Row)> = Vec::new();
    // The (collection, id) of each record that a create op made, for `_writes.created` of a job key.
    let mut created: Vec<(String, String)> = Vec::new();
    // The whole batch is checked before its first guard or hook; a refused batch applies no op.
    let mut failure = check_batch_max_bytes(schema, &ops).err();
    let ops = if failure.is_none() { ops } else { Vec::new() };
    for (index, op) in ops.into_iter().enumerate() {
        let current: Option<&mut dyn HookSession> = match session.as_mut() {
            Some(session) => Some(&mut **session),
            None => None,
        };
        let wanted_version = expect.get(index).copied().flatten();
        let collection = match &op {
            Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. } => collection.clone(),
        };
        // The id comes from the op, not from the stored record: with `records` false there is none (ruling R10). A hook
        // cannot change the id of an insert (`changed_id`), so it is the id that the insert stores.
        let create = match &op {
            Op::Insert { row, .. } => Some(String::from(id_text(row))),
            Op::Update { .. } | Op::Delete { .. } => None,
        };
        match apply(&mut w, current, authority, &place, op, wanted_version) {
            Ok(record) => {
                if let Some(id) = create {
                    created.push((collection.to_string(), id));
                }
                if let Some(record) = record {
                    records.push((collection, record));
                }
            }
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    if failure.is_none() {
        failure = events.into_iter().find_map(|event| w.batch.add_event(schema, event).err());
    }
    let mut failure = failure.or_else(|| w.batch.fatal.clone()).or_else(|| transaction_gone(&tx));
    // The `beforeCommit` hooks run when the ops left a net change (changes that cancel out are none).
    if failure.is_none() && has_net_change(feed) {
        let current: Option<&mut dyn HookSession> = match session.as_mut() {
            Some(session) => Some(&mut **session),
            None => None,
        };
        failure = run_before_commit(&mut w, current, origin, HookAuthority::of(authority)).err();
    }
    let Writing { batch, .. } = w;
    // After the `beforeCommit` hooks, so that their time counts.
    log_slow(&batch.clock, &limits, origin);
    if let Some(error) = failure.or_else(|| batch.fatal.clone()).or_else(|| transaction_gone(&tx)) {
        return Err(error);
    }
    // The statements of `also` see the rows that the ops wrote. An error of them returns before any commit, so the drop
    // of `tx` rolls the ops back with them.
    let ran_also = also.is_some();
    if let Some(also) = also {
        also(&tx)?;
        if let Some(gone) = transaction_gone(&tx) {
            return Err(gone);
        }
        feed.capture.check()?;
    }
    // An enqueue is a change too (plan 2, E10): a batch whose ops cancel out and whose hook enqueued commits its job.
    if !crate::jobs::commits(feed, &batch) {
        let current = batch.seq - 1;
        let current = u64::try_from(current).map_err(|e| write_storage(format!("the sequence number {current} is out of range: {e}")))?;
        if ran_also {
            audit_refused()?;
            // Only private tables of `also` can have changed: they are not collections, so no new number and no commit
            // event, as a system write that changed private tables only (`system_batch`).
            tx.commit().map_err(write_storage)?;
            return Ok((Applied::Unchanged(current), records_after_rollback(conn, schema, &records)?));
        }
        // No net change, as an empty batch: no stamp, no new number, no publish. The writer stores the key after this.
        drop(tx);
        let records = records_after_rollback(conn, schema, &records)?;
        check_answer_size(job_answer(key, &records)?.as_deref(), None)?;
        return Ok((Applied::Unchanged(current), records));
    }
    // A batch has no limit for its own statements (spec section 8.7): its stamp has no end.
    let records: Vec<Row> = records.into_iter().map(|(_, record)| record).collect();
    let answer = job_answer(key, &records)?;
    let created = job_created(key, &created)?;
    check_answer_size(answer.as_deref(), created.as_deref())?;
    let stored = StoredAnswer { answer: answer.as_deref(), created: created.as_deref() };
    write_mark(&tx, mark, batch.seq, at)?;
    let actor = AuditActor::of(origin);
    let audit = tools.audit(schema, &actor).with_jobs(batch.jobs_added).with_events(&batch.events);
    let seq = finish_batch(tx, feed, batch.seq, at, key, stored, None, claim, audit, origin, HookAuthority::of(authority))?;
    Ok((Applied::Committed(seq), records))
}

/// The text that `_writes.answer` stores for the answer `records` of a record write with the key `key`: the JSON array
/// of the records for a job key (a run again gets them as they were at the commit); `None` for a client key, which
/// stores the number only.
fn job_answer(key: Option<&Keyed>, records: &[Row]) -> Result<Option<String>, WriteError> {
    match key {
        Some(keyed) if keyed.is_job() => {
            serde_json::to_string(records).map(Some).map_err(|e| write_storage(format!("the answer of a job write key: {e}")))
        }
        _ => Ok(None),
    }
}

/// The text that `_writes.created` stores for a record write with the key `key`: for a job key, the JSON array of the
/// `[collection, id]` of each record that a create op of the write made (review 5 of 3a, items 3 and 4); `None` for a
/// client key.
fn job_created(key: Option<&Keyed>, created: &[(String, String)]) -> Result<Option<String>, WriteError> {
    match key {
        Some(keyed) if keyed.is_job() => {
            serde_json::to_string(created).map(Some).map_err(|e| write_storage(format!("the creates of a job write key: {e}")))
        }
        _ => Ok(None),
    }
}

/// What `_writes` stores with a job key beside the number: `answer`, and for a record write the records that its
/// creates made (`created`).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StoredAnswer<'a> {
    /// The answer of a job key (`_writes.answer`): the records of a record write, or the result of a transaction's
    /// callback, as JSON text.
    pub(crate) answer: Option<&'a str>,
    /// `_writes.created`: the JSON array of `[collection, id]` of the creates of a record write of a job key.
    pub(crate) created: Option<&'a str>,
}

/// The records of a stored job key (`_writes.answer`): empty when the key stores none.
fn stored_answer_records(text: Option<&str>) -> Result<Vec<Row>, WriteError> {
    text.map_or_else(
        || Ok(Vec::new()),
        |text| ferrobase_json::from_str(text).map_err(|e| write_storage(format!("the stored answer of a write key does not parse: {e}"))),
    )
}

/// The records of a batch with no net change, read again after its rollback: each record as it is stored, with its
/// stored `_version`, in op order; a record that the batch made and removed is left out.
fn records_after_rollback(conn: &Connection, schema: &Schema, records: &[(CollectionName, Row)]) -> Result<Vec<Row>, WriteError> {
    let mut stored = Vec::new();
    for (collection, record) in records {
        let spec = unknown(schema, collection)?;
        if let Some(row) = read_row(conn, collection, spec, &id_text(record))? {
            stored.push(row);
        }
    }
    Ok(stored)
}

/// `audit_read_only` when a statement of the write transaction tried to write the audit log, also when the caller ignored
/// the error of that statement (an `also` step, server code that caught it): the whole write rolls back (design 4.4).
fn audit_refused() -> Result<(), WriteError> {
    if crate::audit::take_refusal() { Err(WriteError::AuditReadOnly) } else { Ok(()) }
}

/// Ends a batch whose ops and `beforeCommit` hooks (`run_before_commit`) all passed: `stamp`, the stored sequence
/// number, the write key (in the same transaction, so that the commit and its key exist together or not at all), and
/// the commit. `stored` is what a job key stores beside its number ([`StoredAnswer`]): the answer as it is at the
/// commit, and the records that the creates of a record write made. `end` is the end of the time of an
/// explicit transaction or of a raw statement: the stamp stops there. `claim` is the claim of a write of a call: the
/// commit step takes it, and a write that its caller abandoned rolls back (the drop of `tx`). `audit` has the actor of
/// the commit and what its audit rows and its `after` rows need (`crate::audit::write_rows`,
/// `crate::after_rows::write_rows`). `origin` and `authority` are those of the commit: its `after` rows store them for
/// the context of their runs. After the commit, the job runner wakes when the transaction added a job
/// (`CommitTools::with_jobs`), and the after runner wakes when the commit wrote an `after` row.
#[expect(clippy::too_many_arguments, reason = "each argument is one part of the commit; a struct would only rename them")]
pub(crate) fn finish_batch(
    tx: rusqlite::Transaction<'_>,
    feed: &Feed<'_>,
    seq: i64,
    at: i64,
    key: Option<&Keyed>,
    stored_answer: StoredAnswer<'_>,
    end: StampEnd<'_>,
    claim: Option<&WriteClaim>,
    audit: CommitTools<'_>,
    origin: &Origin,
    authority: HookAuthority,
) -> Result<u64, WriteError> {
    // No statement of the commit may run in autocommit mode: each would commit at once.
    if let Some(gone) = transaction_gone(&tx) {
        return Err(gone);
    }
    audit_refused()?;
    // A named actor is read in this transaction: a disable that committed before it is seen.
    crate::audit::check_actor(&tx, audit.actor)?;
    // Also here: a statement of the caller's own (the `also` of a system write) has no check of its own.
    feed.capture.check()?;
    // First, so that a refused file field ends the batch before any stamp, and the settle sees only record changes.
    crate::files::refs::settle(&tx, feed, at)?;
    // The document rows follow their record rows in the same transaction (spec 10.1).
    crate::yjs::settle(&tx, feed, at)?;
    // Before the stamp: each audit row has the `_seq` of this commit, so the stamp leaves it, and it goes out with it.
    crate::audit::write_rows(&tx, feed, audit, seq, at)?;
    let Stamped { stamped, tombstones, departures } = stamp(&tx, feed, seq, at, end)?;
    // After the stamp, so that each record has its last `_version`. `_jobs` is not captured: these inserts change no
    // record and are not stamped.
    let after_rows = crate::after_rows::write_rows(&tx, feed, origin, authority, audit, seq, at)?;
    let stored: i64 =
        tx.query_row("UPDATE _meta SET value = value + 1 WHERE key = 'seq' RETURNING value", [], |r| r.get(0)).map_err(write_storage)?;
    if stored != seq {
        return Err(WriteError::Storage(format!("the sequence number moved during the batch: it used {seq}, and stored {stored}")));
    }
    if let Some(keyed @ Keyed { user, key, hash, replace }) = key {
        let replaced = replace.as_ref().map(|replaced| replace_key(&tx, keyed, replaced, stored_answer)).transpose()?;
        let created = replaced.as_deref().or(stored_answer.created);
        tx.execute(
            "INSERT INTO _writes (user, key, hash, seq, answer, created, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![user.id.as_str(), key.as_str(), hash.as_slice(), seq, stored_answer.answer, created, at],
        )
        .map_err(write_storage)?;
    }
    // Again: the audit writer and the stamp change rows too.
    feed.capture.check()?;
    // The last step before the commit: from here the write is decided.
    claim_commit(claim)?;
    tx.commit().map_err(write_storage)?;
    audit.wake(after_rows);
    tracing::debug!(seq, stamped, tombstones, departures, after_rows, "commit");
    u64::try_from(seq).map_err(|e| write_storage(format!("the sequence number {seq} is out of range: {e}")))
}

/// The mark of an impersonation write with where it goes: the marks table of the guard, and the auth scope of the
/// writer, in which the row is written.
#[derive(Clone, Copy)]
pub(crate) struct MarkRow<'a> {
    mark: &'a CommitMark,
    table: &'static str,
    scope: &'a ScopeFlag,
}

/// Where the writer writes a mark: the marks table of the guard and the auth scope of the writer. `None` with no guard.
pub(crate) type MarksTable<'a> = Option<(&'static str, &'a ScopeFlag)>;

/// The error of a marked write on a database with no guard: no table holds its mark.
fn no_marks_table() -> WriteError {
    WriteError::Storage("a marked write needs the auth guard: no table holds its mark".into())
}

/// The mark of a write batch of `user`, checked before the batch runs (review 31 of 1c, item 2): a write of an
/// impersonation session always has its mark, and only such a write has one, so no path can write as the target with
/// no record of the actor. A mark needs the guard (the marks table), and it must name the batch's user. `explicit` is
/// the mark that the batch's caller gave; `inherited` is the mark of its origin (`Origin::mark`): a write of server code
/// that an impersonation write caused (ruling 3 of the merge of 3a into 1c) carries it with any authority.
fn mark_row<'a>(
    user: Option<&User>,
    (explicit, inherited): (Option<&'a CommitMark>, Option<&'a CommitMark>),
    guard: Option<&AuthGuard>,
    scope: &'a ScopeFlag,
) -> Result<Option<MarkRow<'a>>, WriteError> {
    let impersonation = user.filter(|user| user.session.kind == crate::SessionKindValue::Impersonation);
    if explicit.is_some() && impersonation.is_none() {
        return Err(WriteError::Storage("a commit mark goes only with a write of an impersonation session".into()));
    }
    let Some(mark) = explicit.or(inherited) else {
        if impersonation.is_some() {
            return Err(WriteError::Storage("a write of an impersonation session needs its commit mark".into()));
        }
        return Ok(None);
    };
    let Some(guard) = guard else { return Err(no_marks_table()) };
    if impersonation.is_some_and(|user| mark.user != user.id) {
        return Err(WriteError::Storage("the mark of a write names another user than the user of the write".into()));
    }
    Ok(Some(MarkRow { mark, table: guard.marks_table, scope }))
}

/// The mark of a commit of server code (a transaction, a raw statement) whose origin carries one (ruling 3 of the merge
/// of 3a into 1c). `None` when the origin has no mark.
///
/// # Errors
///
/// `storage` for a mark on a database with no guard.
pub(crate) fn origin_mark<'a>(origin: &'a Origin, marks: MarksTable<'a>) -> Result<Option<MarkRow<'a>>, WriteError> {
    let Some(mark) = origin.mark.as_ref() else { return Ok(None) };
    let Some((table, scope)) = marks else { return Err(no_marks_table()) };
    Ok(Some(MarkRow { mark, table, scope }))
}

/// Writes the row of `mark` for the commit `seq` in the open transaction on `conn`, in the auth scope.
///
/// # Errors
///
/// `storage` when the insert fails.
pub(crate) fn write_mark(conn: &Connection, mark: Option<MarkRow<'_>>, seq: i64, at: i64) -> Result<(), WriteError> {
    let Some(MarkRow { mark, table, scope }) = mark else { return Ok(()) };
    let _scope = scope.enter();
    // The table name is a constant of the auth crate, checked by `guard_auth`; each value is bound. The statement is
    // not cached: it is prepared in the scope.
    let sql = format!("INSERT INTO \"{table}\" (\"seq\", \"session\", \"actor\", \"user\", \"at\") VALUES (?1, ?2, ?3, ?4, ?5)");
    conn.execute(&sql, rusqlite::params![seq, mark.session, mark.actor.as_str(), mark.user.as_str(), at])
        .map_err(|error| write_storage(crate::guard::explain(error)))?;
    Ok(())
}

/// What the writer knows of the auth guard: the guard once the auth crate gave it, and the scope of the writer.
#[derive(Clone, Copy)]
struct Auth<'a> {
    guard: Option<&'a AuthGuard>,
    scope: &'a ScopeFlag,
    /// Set by [`Database::user_changes_again`]: the next write path reads each row of the changes table.
    again: &'a AtomicBool,
}

/// Where a write path starts to read the changes table (review 15, item 1): after its last row now, so that the path
/// gives only the rows that it adds; or at the start of the table when [`Database::user_changes_again`] asked for each
/// row again. `None` with no guard. A row is never deleted here: the auth crate deletes it in the transaction that does
/// its effect, so a stop or a failed effect loses no change. The statement is not cached: it is prepared in the scope.
fn changes_mark(conn: &Connection, auth: Auth<'_>) -> rusqlite::Result<Option<i64>> {
    let Some(guard) = auth.guard else { return Ok(None) };
    if auth.again.swap(false, Ordering::SeqCst) {
        return Ok(Some(0));
    }
    let _scope = auth.scope.enter();
    // The table name is a constant of the auth crate, checked by `guard_auth`; no value of a row is in the text.
    let sql = format!("SELECT coalesce(max(\"n\"), 0) FROM \"{}\"", guard.changes_table);
    conn.query_row(&sql, [], |r| r.get(0)).map(Some)
}

/// The rows of the changes table of the guard (ruling R-f) after `after` (see [`changes_mark`]), in the order of `n`,
/// read in the auth scope. With no guard there is no table, and nothing.
fn read_user_changes(conn: &Connection, auth: Auth<'_>, after: Option<i64>) -> rusqlite::Result<Vec<UserChange>> {
    let (Some(guard), Some(after)) = (auth.guard, after) else { return Ok(Vec::new()) };
    let _scope = auth.scope.enter();
    // The table name is a constant of the auth crate, checked by `guard_auth`; no value of a row is in the text.
    let sql = format!("SELECT \"n\", \"user\", \"kind\" FROM \"{}\" WHERE \"n\" > ?1 ORDER BY \"n\"", guard.changes_table);
    conn.prepare(&sql)?.query_map([after], |r| Ok(UserChange { n: r.get(0)?, user: r.get(1)?, kind: r.get(2)? }))?.collect()
}

/// Gives the drained rows to the callback; a panic in it is logged.
fn deliver_user_changes(on_user_changes: &dyn Fn(Vec<UserChange>), changes: Vec<UserChange>) {
    if changes.is_empty() {
        return;
    }
    let count = changes.len();
    if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| on_user_changes(changes))) {
        tracing::error!(count, panic = %panic_message(payload), "the on_user_changes callback panicked");
    }
}

/// [`changes_mark`] before a write path of the writer (a batch, a transaction, a raw statement, a system write, a
/// closure): a failed read gives `Some(0)`, so that each row is read after the path. The path then runs in its own
/// transaction; the writer is the only writer, so the rows above the mark after it are the rows that it added.
fn changes_before(conn: &Connection, auth: Auth<'_>) -> Option<i64> {
    changes_mark(conn, auth).unwrap_or_else(|error| {
        tracing::error!(error = %error, "the changes table was not read before a write; each row is read after it");
        Some(0)
    })
}

/// Gives the rows of the changes table after `after` to the callback, after a write path, whether it committed or not:
/// a path that rolled back added none, and a mark of `Some(0)` (a request to read each row again) gives each row. A
/// failed read asks the next path to read each row. More reads than needed are harmless: the auth crate skips a row that
/// is gone.
fn changes_after(conn: &Connection, auth: Auth<'_>, after: Option<i64>, on_user_changes: &dyn Fn(Vec<UserChange>)) {
    if let Err(error) = drain_alone(conn, auth, after, on_user_changes) {
        auth.again.store(true, Ordering::SeqCst);
        tracing::error!(error = %error, "the user changes of a write were not read; the next write reads them");
    }
}

/// Reads the changes table after `after`, after a `with_writer` closure or at `guard_auth` (`Some(0)`: each row), and
/// gives the rows to the callback. A failure leaves the rows in the table.
fn drain_alone(conn: &Connection, auth: Auth<'_>, after: Option<i64>, on_user_changes: &dyn Fn(Vec<UserChange>)) -> rusqlite::Result<()> {
    let changes = read_user_changes(conn, auth, after)?;
    deliver_user_changes(on_user_changes, changes);
    Ok(())
}

/// A system write's closure, with its value sent away: it runs on the writer thread.
type AlsoJob = Box<dyn FnOnce(&rusqlite::Transaction<'_>) -> Result<(), WriteError> + Send>;

/// The slot of the `also` step of a record write: the writer takes the step out when it runs it, so a write that the
/// writer refused before (`write_conflict`) leaves it for the next attempt.
pub(crate) type AlsoSlot = Arc<Mutex<Option<AlsoJob>>>;

/// The `also` step of [`Database::write_checked_also`], made one time for all attempts of a write: the writer takes it
/// out only when the write gets past its check of the guarded rows, so the same step goes again with a retry after a
/// `write_conflict`, and it runs at most one time.
pub struct WriteAlso<T> {
    job: AlsoSlot,
    value: mpsc::Receiver<T>,
}

impl<T: Send + 'static> WriteAlso<T> {
    /// The step `also`, which runs on the transaction of the write after its ops and its `beforeCommit` hooks. Not
    /// `new`: the authority scan keys a function by its module and name, and its own key keeps the entry narrow.
    pub fn step(also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static) -> WriteAlso<T> {
        let (value_tx, value) = mpsc::channel();
        let job: AlsoJob = Box::new(move |tx| {
            let value = also(tx)?;
            let _ = value_tx.send(value);
            Ok(())
        });
        WriteAlso { job: Arc::new(Mutex::new(Some(job))), value }
    }
}

/// The step of `slot`, taken out: `None` when it ran, or when no step was given.
fn take_also(slot: Option<AlsoSlot>) -> Option<AlsoJob> {
    slot.and_then(|slot| slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take())
}

/// Runs a system write in one transaction (spec 5.4 of 1c): the check `first` (before each op), the ops with full
/// authority and no session (so no rule and no hook other than the seat hooks), `also`, then `finish_batch` (the stamp
/// and the commit). The caller sets the auth scope; the writer reads the changes table after it. Returns the number and
/// whether a new number committed: with no op and no change of a collection row, the current number comes back.
///
/// The seat check (`crate::seat`) runs in `apply` for each op of `users` that grants a seat, on `seat` and with `cause`.
/// It sees only the ops: an auth path must write `users` as an op, never with SQL in `first` or `also`.
///
/// `caller` is the signed-in user who caused the write (an admin route), else `None`. It goes in the origin, so the audit
/// rows and a seat check with no cause name that user. It does not change the authority: the ops still run with full
/// authority and no rule.
fn system_batch(
    conn: &mut Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    tools: Tools<'_>,
    (first, ops, also, at): (Option<AlsoJob>, Vec<Op>, AlsoJob, i64),
    (seat, cause): (crate::seat::SeatSlot, Option<crate::seat::SeatCause>),
    (quiet_unchanged, kind, caller): (bool, ActorKind, Option<User>),
) -> Result<(u64, bool), WriteError> {
    let (tx, seq) = match begin_batch(conn, None)? {
        Begun::Open(tx, seq) => (tx, seq),
        // A batch with no key is never a replay.
        Begun::Replayed(_) => return Err(WriteError::Storage("a system write with no key was taken as a replay".into())),
    };
    if let Some(first) = first {
        first(&tx)?;
    }
    let origin = Origin { kind, ..plain_origin(caller.as_ref()) };
    let place = Place { origin: &origin, outer: None, chain: &[], guards_in_tx: false, records: false };
    let mut w = tools.writing(&tx, schema, feed, Batch::new(seq), None);
    w.seat = seat;
    w.seat_cause = cause;
    let had_ops = !ops.is_empty();
    for op in ops {
        apply(&mut w, None, &Authority::Full, &place, op, None)?;
    }
    let Writing { batch, .. } = w;
    if let Some(error) = batch.fatal.clone().or_else(|| transaction_gone(&tx)) {
        return Err(error);
    }
    also(&tx)?;
    // Before the commits below, which have no `finish_batch`.
    feed.capture.check()?;
    let number = |seq: i64| u64::try_from(seq).map_err(|e| write_storage(format!("the sequence number {seq} is out of range: {e}")));
    // A seed put whose row keeps its values (`quiet_unchanged`) commits its mark only, as `ctx.put` does (the T5 ruling of
    // plan 4d). Its UPDATE touched no `_version` or `_seq`, so the row stays as it was.
    if !had_ops && (feed.capture.recorded() == 0 || (quiet_unchanged && !has_net_change(feed))) {
        audit_refused()?;
        // Only private tables changed: they are not collections, so no new number and no commit event.
        tx.commit().map_err(write_storage)?;
        return Ok((number(seq - 1)?, false));
    }
    let actor = AuditActor::of(&origin);
    let audit = tools.audit(schema, &actor).with_jobs(batch.jobs_added);
    let seq = finish_batch(tx, feed, seq, at, None, StoredAnswer::default(), None, None, audit, &origin, HookAuthority::Full)?;
    tracing::debug!(seq, "system commit");
    Ok((seq, true))
}

/// The check of a user delete with an offboard, in the auth scope: it gives the parties of the offboard.
type PartiesJob = Box<dyn FnOnce(&rusqlite::Transaction<'_>) -> Result<OffboardParties, WriteError> + Send>;

/// The last step of a user delete with an offboard, in the auth scope, with the report of the reassign.
type ReportJob = Box<dyn FnOnce(&rusqlite::Transaction<'_>, &OffboardReport) -> Result<(), WriteError> + Send>;

/// Runs a user delete with its offboard in one transaction (plan offboard, ruling F1). The caller sets the auth scope.
/// `first` runs in the scope; then the writer leaves the scope for the offboard stage (`crate::offboard::run_stage`: the
/// core reassign and the steps of the packages); then the ops (full authority, no session) and `also` run in the scope
/// again, and `finish_batch` commits; a dry run rolls back after `also` (ruling C5). The statement cache is flushed at each
/// change of the scope: the guard decides when a statement is prepared, so a statement that one side prepared must not
/// run on the other side.
fn offboard_batch(
    conn: &mut Connection,
    schema: &Schema,
    feed: &Feed<'_>,
    (tools, scope, actor, commit_origin): (Tools<'_>, &ScopeFlag, AuditActor, &Origin),
    (first, plan, ops, also, at): (PartiesJob, OffboardPlan, Vec<Op>, ReportJob, i64),
) -> Result<OffboardEnd, WriteError> {
    let (tx, seq) = match begin_batch(conn, None)? {
        Begun::Open(tx, seq) => (tx, seq),
        // A batch with no key is never a replay.
        Begun::Replayed(_) => return Err(WriteError::Storage("an offboard write with no key was taken as a replay".into())),
    };
    let parties = first(&tx)?;
    let dry_run = parties.dry_run;
    // The actor of the audit rows is `actor`, not one of the origin: the origin has no caller, so the steps run as before.
    let origin = plain_origin(None);
    let mut w = tools.writing(&tx, schema, feed, Batch::new(seq), None);
    let staged = {
        tx.flush_prepared_statement_cache();
        let _outside = scope.leave();
        let staged = crate::offboard::run_stage(&mut w, &origin, parties, plan);
        tx.flush_prepared_statement_cache();
        staged
    };
    let report = staged?;
    let place = Place { origin: &origin, outer: None, chain: &[], guards_in_tx: false, records: false };
    for op in ops {
        apply(&mut w, None, &Authority::Full, &place, op, None)?;
    }
    let Writing { batch, .. } = w;
    if let Some(error) = batch.fatal.clone().or_else(|| transaction_gone(&tx)) {
        return Err(error);
    }
    also(&tx, &report)?;
    feed.capture.check()?;
    if dry_run {
        // The drop rolls back each change of the write: rows, private tables and the jobs that it enqueued.
        drop(tx);
        return Ok(OffboardEnd::DryRun);
    }
    let changed_rows = feed.capture.recorded() > 0;
    if !changed_rows && batch.jobs_added == 0 && batch.drains_added == 0 && batch.kv_written == 0 && batch.seeded_written == 0 {
        audit_refused()?;
        // Only private tables changed: they are not collections, so no new number and no commit event.
        tx.commit().map_err(write_storage)?;
        let current = u64::try_from(seq - 1).map_err(|e| write_storage(format!("the sequence number {seq} is out of range: {e}")))?;
        return Ok(OffboardEnd::Unchanged(current));
    }
    // The `after` rows take the origin of the commit (ruling F9): their `user` is the caller, as the publish of the writer
    // gives it, and not the local `origin` of the steps, which has no caller.
    let audit = tools.audit(schema, &actor).with_jobs(batch.jobs_added);
    let seq = finish_batch(tx, feed, seq, at, None, StoredAnswer::default(), None, None, audit, commit_origin, HookAuthority::Full)?;
    tracing::debug!(seq, "offboard commit");
    Ok(OffboardEnd::Committed(seq))
}

/// How an offboard write ended.
enum OffboardEnd {
    /// It committed with this new number.
    Committed(u64),
    /// It changed no collection row: no new number; this is the current number.
    Unchanged(u64),
    /// A dry run: it rolled back.
    DryRun,
}

/// Stores a decided refusal under its key, in its own small transaction: the batch's transaction is
/// rolled back and holds nothing. A failure is logged and the refusal still goes to the caller; a retry
/// then runs the batch again, which refuses again.
/// A refused write of a diverged job run does not replace the key at its place (`INSERT OR IGNORE`): nothing
/// committed, so the old key still matches what is stored, and no key above it is removed.
fn store_refusal(conn: &mut Connection, user: &User, key: &WriteKey, hash: &PayloadHash, at: i64, error: &WriteError) {
    let stored = (|| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO _writes (user, key, hash, code, message, field, reason, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                user.id.as_str(),
                key.as_str(),
                hash.as_slice(),
                error.code(),
                capped(&error.to_string(), MAX_STORED_MESSAGE),
                error.field().map(|field| capped(field, MAX_STORED_NAME)),
                error.reason().map(|reason| capped(reason, MAX_STORED_NAME)),
                at
            ],
        )?;
        tx.commit()
    })();
    if let Err(failure) = stored {
        tracing::error!(error = %failure, code = error.code(), "a refusal was not stored with its write key");
    }
}

/// Stores the answer of a keyed batch with no net change (`Applied::Unchanged`): the key with its payload hash and the
/// current number `seq` (and, for a job key, its `answer`, as `finish_batch` stores it), in its own small transaction
/// after the batch's rollback, as `store_refusal` does. So a resend
/// of the key gets this answer and does not run again, and the key with another payload is `key_reused` (spec 2a
/// section 9). It writes only `_writes`: no row of a collection, no new number, no stamp, no `Commit` (the capture
/// skips tables whose name starts with `_`). The writer is one thread, so no command runs between the rollback and
/// this. A failure is logged and the answer still goes to the caller; a resend then runs the batch again, which has
/// no net change again unless another write came in between.
pub(crate) fn store_unchanged(conn: &mut Connection, keyed: &Keyed, seq: u64, answer: Option<&str>, at: i64) {
    let Keyed { user, key, hash, replace } = keyed;
    let stored = (|| {
        let seq = i64::try_from(seq).map_err(write_storage)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(write_storage)?;
        // A key of a divergence replaces the stored one here too.
        let new = StoredAnswer { answer, created: None };
        let created = replace.as_ref().map(|replaced| replace_key(&tx, keyed, replaced, new)).transpose()?;
        tx.execute(
            "INSERT OR IGNORE INTO _writes (user, key, hash, seq, answer, created, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![user.id.as_str(), key.as_str(), hash.as_slice(), seq, answer, created, at],
        )
        .map_err(write_storage)?;
        tx.commit().map_err(write_storage)
    })();
    if let Err(failure) = stored {
        tracing::error!(error = %failure, "the answer of a batch with no change was not stored with its write key");
    }
}

/// The origin of a write with no request id: `Database::write`, `write_as` and `write_keyed`.
fn plain_origin(caller: Option<&User>) -> Origin {
    Origin::new(String::new(), caller.cloned())
}

/// A duration in milliseconds, at most `i64::MAX`.
pub(crate) fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The trim of spec section 7, in its own transaction: the tombstones and write keys older than their
/// retention go, and the horizon becomes at least the largest sequence number of a removed tombstone.
/// The horizon is a sequence number, not a time, so a clock that goes back can only make a reconnect
/// take a snapshot, never make a delta incomplete. The tombstones and departures of a live watch stay for the
/// retention of the watch, and each removal raises its horizons of `_horizons` (`crate::departures::trim`, plan
/// dav-1b, rulings 16 and 17).
fn trim(conn: &mut Connection, now: i64, retention: &Retention, watched: &WatchSet) -> rusqlite::Result<TrimReport> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let crate::departures::Trimmed { tombstones: deleted, departures } = crate::departures::trim(&tx, now, retention.tombstones, watched)?;
    if let Some(largest) = deleted.iter().max() {
        tx.execute("UPDATE _meta SET value = max(value, ?1) WHERE key = 'horizon'", [largest])?;
    }
    let write_keys = tx.execute("DELETE FROM _writes WHERE at < ?1", [now.saturating_sub(millis(retention.write_keys))])?;
    let failed_jobs = crate::jobs::trim_failed(&tx, now.saturating_sub(millis(retention.failed_jobs)))?;
    if failed_jobs > 0 {
        tracing::debug!(failed_jobs, "the trim removed failed jobs");
    }
    let expired_kv = crate::kv::trim_expired(&tx, now)?;
    if expired_kv > 0 {
        tracing::debug!(expired_kv, "the trim removed expired key-value rows");
    }
    let ended_limits = crate::kv::trim_ended_limits(&tx, now)?;
    if ended_limits > 0 {
        tracing::debug!(ended_limits, "the trim removed the counters of ended limit windows");
    }
    let ended_codes = crate::route_codes::trim(&tx, now)?;
    if ended_codes > 0 {
        tracing::debug!(ended_codes, "the trim removed ended route codes");
    }
    let horizon = read_meta(&tx, "horizon")?;
    tx.commit()?;
    tracing::debug!(tombstones = deleted.len(), departures, write_keys, horizon, "trim");
    Ok(TrimReport { tombstones: deleted.len(), departures, write_keys, horizon })
}

/// A value of `_meta` as a sequence number.
fn read_meta(conn: &Connection, key: &str) -> rusqlite::Result<u64> {
    let value: i64 = conn.query_row("SELECT value FROM _meta WHERE key = ?1", [key], |r| r.get(0))?;
    u64::try_from(value).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(e)))
}

/// The `_meta` key of the marker of a `with_writer` closure that has not ended. The writer sets it
/// before the closure, and clears it after the closure in the transaction that moves the number up and
/// raises the horizon. An open that finds it (a crash between the two) does the raise itself.
const DIRTY: &str = "dirty";

/// Clears the marker of a `with_writer` closure, and first, when `raise` is set, moves the sequence number up by 1 and
/// raises the horizon to it (`raise_unstamped`), in one transaction: the marker never goes while the horizon is low.
/// Gives the new number when it raised.
fn end_closure(conn: &mut Connection, raise: bool) -> rusqlite::Result<Option<u64>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let raised = if raise { Some(raise_unstamped(&tx)?) } else { None };
    tx.execute("DELETE FROM _meta WHERE key = ?1", [DIRTY])?;
    tx.commit()?;
    Ok(raised)
}

/// Marks changes that have no `_seq` (raw SQL of a `with_writer` closure, an operation, a down step, an uninstall, a
/// restore by another tool): moves the sequence number up by 1 with no stamp on a row, and raises the horizon and each
/// horizon of `_horizons` to the new number (`raise_horizon`). Gives the new `_meta.seq` (the value of the commit watch;
/// it is not a commit, and `on_commit` does not get it: `wake_raised`). A cursor
/// at the old number or below is then refused (a delta, a follow, a DAV token), so its client reads in full and sees
/// the changes; without the move up, a cursor at the current number would be at the horizon, and get an empty delta.
///
/// The caller runs it on the writer's connection inside a transaction: the one of the changes (or of the clear of their
/// marker), so the number and the horizon move with them or not at all. In autocommit the two moves would commit apart,
/// and a reader between them would see the new number with the old horizon.
///
/// # Errors
///
/// A SQLite failure.
pub fn raise_unstamped(conn: &Connection) -> rusqlite::Result<u64> {
    conn.execute("UPDATE _meta SET value = value + 1 WHERE key = 'seq'", [])?;
    raise_horizon(conn)?;
    read_meta(conn, "seq")
}

/// Sets the horizon, and each horizon of `_horizons` (plan dav-1b, ruling 16), to the current sequence number; none
/// goes down. Each path that raises the horizon after changes with no stamp (a `with_writer` closure, an operation, an
/// open after a closure that did not end, `Database::raise_horizon`) comes here through `raise_unstamped`, which first
/// moves the number up by 1, so no departure that such a change did not write can be missed by a scope read from below
/// it, and no cursor at the number before the change gets an empty delta.
fn raise_horizon(conn: &Connection) -> rusqlite::Result<u64> {
    conn.execute("UPDATE _meta SET value = max(value, (SELECT value FROM _meta WHERE key = 'seq')) WHERE key = 'horizon'", [])?;
    conn.execute("UPDATE _horizons SET seq = max(seq, (SELECT value FROM _meta WHERE key = 'seq'))", [])?;
    read_meta(conn, "horizon")
}

/// A write batch for the writer thread.
pub(crate) struct WriteCommand {
    authority: Authority,
    origin: Origin,
    ops: Vec<Op>,
    key: Option<Keyed>,
    /// The session of the batch; it ends (and its runtime is free) when the batch ends.
    session: Option<Box<dyn HookSession>>,
    records: bool,
    /// The claim of a caller that can end (`Database::write_unless_gone`): the writer runs the write only when it takes
    /// the claim before the caller gives it up.
    claim: Option<Arc<WriteClaim>>,
    /// The mark of a write of an impersonation session (part 1c, spec 21).
    mark: Option<CommitMark>,
    /// The generation of the writer under which the sync hub decided the guards of the write (`Served::stamp`); `None`
    /// for a write that no guard decision of the hub precedes.
    decided: Option<u64>,
    /// The rows that the guards of the write read before the transaction, with their versions (`crate::Decided::read`):
    /// the writer checks them before the first op.
    read: Vec<crate::GuardedVersion>,
    /// The `_version` that the caller read for each op (`Database::write_checked`): empty, or one item for each op.
    expect: Vec<Option<i64>>,
    /// Statements that run in the same transaction after the ops and the `beforeCommit` hooks
    /// (`Database::write_checked_also`): an error of them rolls the whole batch back. The writer takes them out of the
    /// slot only after the check of `read`, so that the caller can send them again after a `write_conflict`.
    also: Option<AlsoSlot>,
    /// The events of the commit (`Database::write_events`), checked by the writer after the ops. A batch with events
    /// commits, also with no op.
    events: Vec<crate::audit::AuditEvent>,
    /// The session of the seat check of a write with no session of its own, taken before the send
    /// (`Database::enqueue`, `crate::seat`).
    seat: crate::seat::SeatSlot,
    span: crate::TraceContext,
    reply: Sender<Result<Written, WriteError>>,
}

impl WriteCommand {
    /// True for a batch with no op, no key, no `also` step and no event: it only reads the sequence number.
    fn is_empty(&self) -> bool {
        self.ops.is_empty() && self.key.is_none() && self.also.is_none() && self.events.is_empty()
    }
}

/// Who comes first for a write of a call of server code (spec 8.9): the writer, or the end of the call. Each write path
/// of a call uses one: a record write (`Database::write_unless_gone`), a raw write (`Database::sql_unless_gone`) and each
/// request of `db.transaction`, its commit too (`TxHandle::request_claimed`).
/// - The writer takes the claim when it begins the write (`begin`), and again at the commit step (`commit`), the last
///   step before SQLite's `COMMIT`.
/// - The end of a call at its limit gives the claim up (`give_up`). When the writer has not begun the write, the write
///   does not run. When it has, the end waits for the write's answer; the hook limits bound the wait. When the writer
///   gives that write back with no op run (`unbegin`, after a `write_conflict`), the claim is gone, so the caller's
///   retry does not run either.
/// - The end of a call that cannot wait (its future is dropped) abandons the claim (`abandon`). When the writer has not
///   begun the write, the write does not run. When it has, the writer rolls the write back at its commit step.
///
/// So no write commits after the end of its call. The one exception: an end that cannot wait and that comes after the
/// writer passed its commit step. Then only SQLite's `COMMIT` of a write that was decided before the end is left.
#[derive(Debug, Default)]
pub struct WriteClaim(AtomicU8);

/// The states of a [`WriteClaim`].
const CLAIM_WAITING: u8 = 0;
const CLAIM_BEGUN: u8 = 1;
const CLAIM_GONE: u8 = 2;
const CLAIM_COMMITTING: u8 = 3;
const CLAIM_ABANDONED: u8 = 4;
/// Begun, and the caller gave it up after that (`give_up` waits for the write's answer).
const CLAIM_BEGUN_GIVEN_UP: u8 = 5;

impl WriteClaim {
    /// A claim that neither side took.
    #[must_use]
    pub fn new() -> Arc<WriteClaim> {
        Arc::new(WriteClaim(AtomicU8::new(CLAIM_WAITING)))
    }

    /// Moves the claim by the first entry of `moves` whose start is the current state, and gives the state that it
    /// moved from (or the current state when no entry starts there). A lost race reads the state again.
    fn step(&self, moves: &[(u8, u8)]) -> u8 {
        loop {
            let now = self.0.load(Ordering::SeqCst);
            let Some(&(_, to)) = moves.iter().find(|(from, _)| *from == now) else { return now };
            if self.0.compare_exchange(now, to, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return now;
            }
        }
    }

    /// The end of a call that can wait: true when the write will not run (the writer had not begun it, or it was
    /// abandoned); false when the writer began it, so that the end must wait for its answer. A begun claim records the
    /// end, so that a write that the writer gives back (`unbegin`, after a `write_conflict`) does not run again.
    pub fn give_up(&self) -> bool {
        let from = self.step(&[(CLAIM_WAITING, CLAIM_GONE), (CLAIM_BEGUN, CLAIM_BEGUN_GIVEN_UP)]);
        matches!(from, CLAIM_WAITING | CLAIM_GONE | CLAIM_ABANDONED)
    }

    /// The end of a call that cannot wait: a write that the writer has not begun does not run, and a begun write that
    /// has not reached its commit step rolls back there.
    pub fn abandon(&self) {
        self.step(&[(CLAIM_WAITING, CLAIM_GONE), (CLAIM_BEGUN, CLAIM_ABANDONED), (CLAIM_BEGUN_GIVEN_UP, CLAIM_ABANDONED)]);
    }

    /// True when the caller gave the claim up before the writer began: the write must not run.
    #[must_use]
    pub fn is_gone(&self) -> bool {
        self.0.load(Ordering::SeqCst) == CLAIM_GONE
    }

    /// The writer: true when it may run the write (the caller had not given it up).
    pub(crate) fn begin(&self) -> bool {
        self.0.compare_exchange(CLAIM_WAITING, CLAIM_BEGUN, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }

    /// The writer, after a write that it began ran no op (`write_conflict`): the claim goes back to "not begun", so that
    /// the caller can send the write again with the same claim. A claim that the caller gave up or abandoned meanwhile
    /// becomes gone, so the next attempt does not run.
    pub(crate) fn unbegin(&self) {
        self.step(&[(CLAIM_BEGUN, CLAIM_WAITING), (CLAIM_BEGUN_GIVEN_UP, CLAIM_GONE), (CLAIM_ABANDONED, CLAIM_GONE)]);
    }

    /// The writer, at the commit step: true when it may commit (the caller did not abandon the write). A claim that the
    /// caller gave up after the writer began it still commits: the end waits for it.
    pub(crate) fn commit(&self) -> bool {
        let from = self.step(&[(CLAIM_BEGUN, CLAIM_COMMITTING), (CLAIM_BEGUN_GIVEN_UP, CLAIM_COMMITTING)]);
        matches!(from, CLAIM_BEGUN | CLAIM_BEGUN_GIVEN_UP)
    }
}

/// The commit step of a claimed write: `server_error` when its caller abandoned it, so that the writer rolls it back.
fn claim_commit(claim: Option<&WriteClaim>) -> Result<(), WriteError> {
    match claim {
        Some(claim) if !claim.commit() => {
            tracing::debug!("the caller of a write ended before its commit; the write rolls back");
            Err(WriteError::ServerError("the caller ended before the commit of its write".into()))
        }
        _ => Ok(()),
    }
}

/// Each command carries the caller's `TraceContext` (its dispatcher and its span), so that the writer thread's events,
/// and the hook calls that the writer makes, keep the caller's context (spec 12.2, item 4).
pub(crate) enum WriterCommand {
    Write(Box<WriteCommand>),
    /// An explicit transaction of server code: the writer serves its requests until it ends (`crate::tx`).
    Transaction(Box<TransactionCommand>),
    /// A raw statement of server code that writes, as its own transaction (`crate::raw_sql`).
    Sql(Box<SqlCommand>),
    Run {
        job: Box<dyn FnOnce(&mut Connection) + Send>,
        span: crate::TraceContext,
        done: Sender<Result<(), WriterError>>,
    },
    /// A package operation (`Database::operation`, ruling 17 of plan 4c): `job` runs on the closure path of `Run`, in
    /// the auth scope. When it gives true (its work succeeded), the writer installs `next` and calls `swap` before it
    /// takes the next command.
    Operation {
        job: Box<dyn FnOnce(&mut Connection) -> bool + Send>,
        next: Box<NextGeneration>,
        swap: Box<dyn FnOnce() + Send>,
        span: crate::TraceContext,
        done: Sender<Result<(), WriterError>>,
    },
    Trim {
        span: crate::TraceContext,
        reply: Sender<Result<TrimReport, WriterError>>,
    },
    /// `PRAGMA optimize` at once (`Database::optimize_now`), outside change capture.
    Optimize {
        span: crate::TraceContext,
        reply: Sender<Result<OptimizeReport, WriterError>>,
    },
    /// A command of the job runner (spec 11.3 and 11.5): a claim, the end of a run, or the recovery after a stop. Each
    /// is its own small transaction on `_jobs`, at the writer's time.
    Jobs {
        command: crate::jobs::JobCommand,
        span: crate::TraceContext,
        reply: Sender<Result<crate::jobs::JobAnswer, WriteError>>,
    },
    /// Stores a decided refusal under a write key (a guard's refusal, before any transaction), then answers with what
    /// the key holds after it: the refusal, or the answer of a write that took the key first.
    StoreRefusal {
        keyed: Keyed,
        error: WriteError,
        span: crate::TraceContext,
        reply: Sender<Result<Written, WriteError>>,
    },
    /// The oldest row of `_drains` (`Database::drain_step`): the caller takes the session of its step before the step.
    DrainNext {
        reply: Sender<Result<Option<crate::drain::Waiting>, WriteError>>,
    },
    /// One step of the drain `id` (`drain_batch`), with the session of its hooks.
    DrainStep {
        id: String,
        session: Option<Box<dyn HookSession>>,
        span: crate::TraceContext,
        reply: Sender<Result<DrainStep, WriteError>>,
    },
    /// The orderly stop: the writer removes the mark of an open database (`mark_closed`), closes its connection, and
    /// then answers `reply`.
    Shutdown {
        reply: Sender<Result<(), WriterError>>,
    },
    /// Ends the loop with no `mark_closed`, as a kill of the process does.
    #[cfg(any(test, feature = "test-support"))]
    StopUnclean,
    /// Panics on the writer thread: the writer dies (`WriterEnd::Died`).
    #[cfg(any(test, feature = "test-support"))]
    PanicForTests,
    /// A system write of the auth crate (part 1c, spec 5.4): in the auth scope, with full authority and no session. It
    /// also carries the write of a Rust package (`package_write`), which runs outside the auth scope.
    System {
        /// False for the write of a Rust package, which runs outside the auth scope.
        in_scope: bool,
        /// True for a seed put (`Database::seed_put`): a write with no net change of a collection row commits with no new
        /// number, as a mark only (the T5 ruling of plan 4d).
        quiet_unchanged: bool,
        /// The actor kind of the audit rows of the write: `cli` for an op of the control socket, else `system`.
        kind: ActorKind,
        /// The signed-in user who caused the write (an admin route, `Database::system_write_checked_by`); `None` for
        /// each other system write.
        caller: Option<User>,
        first: Option<AlsoJob>,
        ops: Vec<Op>,
        also: AlsoJob,
        /// The session of the seat check, taken before the send (`crate::seat`).
        seat: crate::seat::SeatSlot,
        /// The cause of a seated system write (`Database::system_write_seated`); `None` for each other.
        cause: Option<crate::seat::SeatCause>,
        span: crate::TraceContext,
        reply: Sender<Result<u64, WriteError>>,
    },
    /// A user delete with its offboard (`offboard_batch`): a system write whose middle stage runs outside the auth scope.
    Offboard {
        /// The actor of the audit rows of the write (`Database::offboard_write_as`).
        actor: AuditActor,
        /// The signed-in user who caused the delete (R44, `Database::offboard_write_by`): the caller of the origin of the
        /// published commit. `None` for each other delete.
        caller: Option<User>,
        first: PartiesJob,
        plan: OffboardPlan,
        ops: Vec<Op>,
        also: ReportJob,
        span: crate::TraceContext,
        /// The number of the commit; `None` for a dry run.
        reply: Sender<Result<Option<u64>, WriteError>>,
    },
    /// The guard of the auth tables (part 1c, spec 5.5), on the writer; then each row of the changes table goes out.
    Guard {
        guard: AuthGuard,
        done: Sender<Result<(), WriterError>>,
    },
    /// An enqueue outside a transaction: its own small write transaction on `_jobs` only, with no sequence number and
    /// no `Commit` (spec 10.4, 11.2). `claim` is the claim of the request of a call (spec 8.9).
    Enqueue {
        origin: Origin,
        job: crate::jobs::NewJob,
        claim: Option<Arc<WriteClaim>>,
        /// True: a `running` job of the key stops the insert too (`Database::enqueue_job_if_idle`).
        unless_running: bool,
        span: crate::TraceContext,
        reply: Sender<Result<crate::jobs::Enqueued, DbError>>,
    },
    /// A KV write outside a transaction: its own small write transaction on `_kv` only (a counted limit hit: on
    /// `_kv_limits` only), with no sequence number and no `Commit` (ruling 20). `claim` is the claim of the request of a
    /// call (spec 8.9).
    Kv {
        op: crate::kv::KvOp,
        claim: Option<Arc<WriteClaim>>,
        span: crate::TraceContext,
        reply: Sender<Result<crate::kv::KvAnswer, DbError>>,
    },
    /// An issue or a redeem of a one-time code (ruling 23): its own small write transaction on `_route_codes` only, with
    /// no sequence number and no `Commit`. `claim` is the claim of the request of a call (spec 8.9).
    Code {
        op: crate::route_codes::CodeOp,
        claim: Option<Arc<WriteClaim>>,
        span: crate::TraceContext,
        reply: Sender<Result<crate::route_codes::CodeAnswer, DbError>>,
    },
    /// A change of the schedule table (ruling 22): its own small write transaction on `_cron` (and `_jobs` for a fire),
    /// with no sequence number and no `Commit`.
    Cron {
        op: crate::cron::CronOp,
        span: crate::TraceContext,
        reply: Sender<Result<crate::cron::CronAnswer, DbError>>,
    },
    /// A write on the tables of files: its own small write transaction on `_files`, `_file_refs`, `_file_trash`, `_file_thumbs`
    /// and `_file_store` only, with no sequence number and no `Commit`.
    Files {
        op: crate::files::FilesOp,
        span: crate::TraceContext,
        reply: Sender<Result<crate::files::FilesAnswer, DbError>>,
    },
    /// A write of the Yjs store (`crate::yjs`): its own small write transaction on the four `_yjs_` tables only, with no
    /// sequence number and no `Commit`.
    Yjs {
        op: Box<crate::yjs::YjsOp>,
        span: crate::TraceContext,
        reply: Sender<Result<crate::yjs::YjsAnswer, crate::yjs::StoreError>>,
    },
    /// Replaces the provided part of the audit set (`Database::install_audit`): the writer checks the entries against its
    /// own schema, then serves a copy of it with the new set. No transaction: the next batch reads the new set. A
    /// `stamp` older than the stamp of the set of the writer changes nothing (the answer is `false`).
    Audit {
        provided: Vec<crate::audit::AuditRegistration>,
        stamp: u64,
        span: crate::TraceContext,
        reply: Sender<Result<bool, crate::audit::AuditRegistrationError>>,
    },
    /// Replaces the `after` hooks of the writer (`Database::set_after_hooks`). No transaction: the next commit reads the
    /// new set. A `stamp` older than the stamp of the set of the writer changes nothing. No answer: the pool sends it
    /// under the lock of its generation, and must not wait for the writer there.
    AfterHooks {
        set: Arc<AfterSet>,
        stamp: u64,
        span: crate::TraceContext,
    },
    /// Replaces the live watches of a package (`Database::watch`): its own small transaction on `_horizons` only, with
    /// no sequence number and no `Commit`. The writer then holds the watch set of the table.
    Watch {
        package: PackageName,
        watches: Vec<Watch>,
        span: crate::TraceContext,
        reply: Sender<Result<(), WatchError>>,
    },
    /// Turns the read-only mode on (`Database::enter_read_only`). The writer takes it after the command before it, so the
    /// batch in progress has ended; then it answers with the sequence number of the last commit.
    EnterReadOnly {
        reply: tokio::sync::oneshot::Sender<Result<u64, WriterError>>,
    },
}

impl WriterCommand {
    /// True for a command that writes the database: the writer refuses it while the read-only mode is on. An empty batch
    /// with no key and no `also` step only reads the sequence number (an `also` step can write private tables with no op).
    /// The guard is set once at the start, and the stop must run.
    fn writes(&self) -> bool {
        match self {
            WriterCommand::Write(write) => !write.is_empty(),
            WriterCommand::Transaction(_)
            | WriterCommand::Sql(_)
            | WriterCommand::Run { .. }
            | WriterCommand::Operation { .. }
            | WriterCommand::Trim { .. }
            | WriterCommand::Optimize { .. }
            | WriterCommand::Jobs { .. }
            | WriterCommand::StoreRefusal { .. }
            | WriterCommand::System { .. }
            | WriterCommand::Offboard { .. }
            | WriterCommand::Enqueue { .. }
            | WriterCommand::Kv { .. }
            | WriterCommand::Code { .. }
            | WriterCommand::Cron { .. }
            | WriterCommand::Files { .. }
            | WriterCommand::Yjs { .. }
            | WriterCommand::DrainStep { .. }
            | WriterCommand::Watch { .. } => true,
            WriterCommand::Guard { .. }
            | WriterCommand::DrainNext { .. }
            | WriterCommand::Shutdown { .. }
            | WriterCommand::EnterReadOnly { .. }
            | WriterCommand::Audit { .. }
            | WriterCommand::AfterHooks { .. } => false,
            #[cfg(any(test, feature = "test-support"))]
            WriterCommand::StopUnclean | WriterCommand::PanicForTests => false,
        }
    }

    /// The name of the command, for the hold of a test (`Database::hold_next_write_for_tests`).
    #[cfg(any(test, feature = "test-support"))]
    fn kind(&self) -> &'static str {
        match self {
            WriterCommand::Write(_) => "write",
            WriterCommand::Transaction(_) => "transaction",
            WriterCommand::Sql(_) => "sql",
            WriterCommand::Run { .. } => "run",
            WriterCommand::Operation { .. } => "operation",
            WriterCommand::Trim { .. } => "trim",
            WriterCommand::Optimize { .. } => "optimize",
            WriterCommand::Jobs { .. } => "jobs",
            WriterCommand::StoreRefusal { .. } => "store_refusal",
            WriterCommand::System { .. } => "system",
            WriterCommand::Offboard { .. } => "offboard",
            WriterCommand::Enqueue { .. } => "enqueue",
            WriterCommand::Kv { .. } => "kv",
            WriterCommand::Code { .. } => "code",
            WriterCommand::Cron { .. } => "cron",
            WriterCommand::Files { .. } => "files",
            WriterCommand::Yjs { .. } => "yjs",
            WriterCommand::Watch { .. } => "watch",
            WriterCommand::DrainNext { .. } => "drain_next",
            WriterCommand::DrainStep { .. } => "drain_step",
            WriterCommand::Audit { .. } => "audit",
            WriterCommand::AfterHooks { .. } => "after_hooks",
            WriterCommand::Guard { .. } => "guard",
            WriterCommand::Shutdown { .. } => "shutdown",
            WriterCommand::EnterReadOnly { .. } => "enter_read_only",
            WriterCommand::StopUnclean => "stop_unclean",
            WriterCommand::PanicForTests => "panic",
        }
    }

    /// The read-only rule of the writer: a command of [`WriterCommand::writes`] gets the answer `read_only` and gives
    /// `None` (nothing of it runs); each other command comes back to run.
    fn refuse_read_only(self) -> Option<WriterCommand> {
        if !self.writes() {
            return Some(self);
        }
        let read_only = || DbError::from(&WriteError::ReadOnly);
        match self {
            WriterCommand::Write(write) => {
                let WriteCommand { session, reply, .. } = *write;
                drop(session);
                let _ = reply.send(Err(WriteError::ReadOnly));
            }
            WriterCommand::Transaction(command) => {
                let TransactionCommand { session, begun, .. } = *command;
                drop(session);
                let _ = begun.send(Err(WriteError::ReadOnly));
            }
            WriterCommand::Sql(command) => {
                let _ = command.reply.send(Err(read_only()));
            }
            WriterCommand::Run { done, .. } | WriterCommand::Operation { done, .. } => {
                let _ = done.send(Err(WriterError::ReadOnly));
            }
            WriterCommand::Trim { reply, .. } => {
                let _ = reply.send(Err(WriterError::ReadOnly));
            }
            WriterCommand::Optimize { reply, .. } => {
                let _ = reply.send(Err(WriterError::ReadOnly));
            }
            WriterCommand::Jobs { reply, .. } => {
                let _ = reply.send(Err(WriteError::ReadOnly));
            }
            WriterCommand::StoreRefusal { reply, .. } => {
                let _ = reply.send(Err(WriteError::ReadOnly));
            }
            WriterCommand::System { reply, .. } => {
                let _ = reply.send(Err(WriteError::ReadOnly));
            }
            WriterCommand::Offboard { plan, reply, .. } => {
                drop(plan);
                let _ = reply.send(Err(WriteError::ReadOnly));
            }
            WriterCommand::Enqueue { reply, .. } => {
                let _ = reply.send(Err(read_only()));
            }
            WriterCommand::Kv { reply, .. } => {
                let _ = reply.send(Err(read_only()));
            }
            WriterCommand::Code { reply, .. } => {
                let _ = reply.send(Err(read_only()));
            }
            WriterCommand::Cron { reply, .. } => {
                let _ = reply.send(Err(read_only()));
            }
            WriterCommand::Files { reply, .. } => {
                let _ = reply.send(Err(read_only()));
            }
            WriterCommand::Yjs { reply, .. } => {
                let _ = reply.send(Err(crate::yjs::StoreError::ReadOnly));
            }
            WriterCommand::Watch { reply, .. } => {
                let _ = reply.send(Err(WatchError::ReadOnly));
            }
            WriterCommand::DrainStep { session, reply, .. } => {
                drop(session);
                let _ = reply.send(Err(WriteError::ReadOnly));
            }
            command @ (WriterCommand::Guard { .. }
            | WriterCommand::DrainNext { .. }
            | WriterCommand::Shutdown { .. }
            | WriterCommand::EnterReadOnly { .. }
            | WriterCommand::Audit { .. }
            | WriterCommand::AfterHooks { .. }) => {
                return Some(command);
            }
            #[cfg(any(test, feature = "test-support"))]
            command @ (WriterCommand::StopUnclean | WriterCommand::PanicForTests) => return Some(command),
        }
        None
    }
}

/// The small write transaction of a write on the tables of files, as `cron_alone`.
fn files_alone(
    conn: &mut Connection,
    schema: &Schema,
    op: &crate::files::FilesOp,
    now_ms: i64,
) -> Result<crate::files::FilesAnswer, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|error| DbError::from(&write_storage(error)))?;
    let answer = match op {
        // The sweep reads the schema, which the other ops do not.
        crate::files::FilesOp::SweepRefs => crate::files::refs::sweep_refs(&tx, schema, now_ms)
            .map(crate::files::FilesAnswer::Swept)
            .map_err(|error| DbError::from(&error))?,
        _ => crate::files::apply_on(&tx, op, now_ms)?,
    };
    tx.commit().map_err(|error| DbError::from(&write_storage(error)))?;
    Ok(answer)
}

/// The small write transaction of a schedule change, as `kv_alone` without a claim: no caller waits on a schedule.
fn cron_alone(
    conn: &mut Connection,
    op: &crate::cron::CronOp,
    now_ms: i64,
    seed: Option<&SeedSource>,
    next_job: &AtomicU64,
) -> Result<crate::cron::CronAnswer, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|error| DbError::from(&write_storage(error)))?;
    let answer = crate::cron::apply_on(&tx, op, now_ms, seed, next_job)?;
    tx.commit().map_err(|error| DbError::from(&write_storage(error)))?;
    Ok(answer)
}

/// The small write transaction of a KV write outside a transaction, as `enqueue_alone`: `begin` of the claim before the
/// statement, the statement, `commit` of the claim before the commit.
fn kv_alone(conn: &mut Connection, op: &crate::kv::KvOp, now_ms: i64, claim: Option<&WriteClaim>) -> Result<crate::kv::KvAnswer, DbError> {
    if claim.is_some_and(|claim| !claim.begin()) {
        tracing::debug!("the caller of a key-value write ended before the writer reached it; it does not run");
        return Err(DbError::from(&WriteError::ServerError("the caller ended before the writer reached its key-value write".into())));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|error| DbError::from(&write_storage(error)))?;
    let answer = crate::kv::apply_on(&tx, op, now_ms)?;
    claim_commit(claim).map_err(|error| DbError::from(&error))?;
    tx.commit().map_err(|error| DbError::from(&write_storage(error)))?;
    Ok(answer)
}

/// The small write transaction of an issue or a redeem of a code, as `kv_alone`. A redeem that gives `Invalid` still
/// commits: a wrong try raised `tries`.
fn code_alone(
    conn: &mut Connection,
    op: &crate::route_codes::CodeOp,
    now_ms: i64,
    claim: Option<&WriteClaim>,
) -> Result<crate::route_codes::CodeAnswer, DbError> {
    if claim.is_some_and(|claim| !claim.begin()) {
        tracing::debug!("the caller of a code write ended before the writer reached it; it does not run");
        return Err(DbError::from(&WriteError::ServerError("the caller ended before the writer reached its code write".into())));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|error| DbError::from(&write_storage(error)))?;
    let answer = crate::route_codes::apply_on(&tx, op, now_ms)?;
    claim_commit(claim).map_err(|error| DbError::from(&error))?;
    tx.commit().map_err(|error| DbError::from(&write_storage(error)))?;
    Ok(answer)
}

/// The small write transaction of an enqueue outside a transaction: `begin` of the claim before the insert, the insert,
/// `commit` of the claim before the commit. A claim that the writer cannot take writes nothing.
fn enqueue_alone(
    conn: &mut Connection,
    origin: &Origin,
    job: &crate::jobs::NewJob,
    now_ms: i64,
    claim: Option<&WriteClaim>,
    new_id: impl FnOnce() -> String,
    unless_running: bool,
) -> Result<crate::jobs::Enqueued, DbError> {
    if claim.is_some_and(|claim| !claim.begin()) {
        tracing::debug!(request_id = %origin.request_id, "the caller of an enqueue ended before the writer reached it; it does not run");
        return Err(DbError::from(&WriteError::ServerError("the caller ended before the writer reached its enqueue".into())));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|error| DbError::from(&write_storage(error)))?;
    // One writer: no claim of a job comes between the check and the insert.
    if unless_running && let Some(id) = crate::jobs::active_on(&tx, &job.package, &job.name, job.key.as_deref())? {
        return Ok(crate::jobs::Enqueued { id, added: false });
    }
    let enqueued = crate::jobs::enqueue_on(&tx, job, origin, now_ms, &new_id())?;
    // The commit step: a call that ended (and could not wait) leaves no job; the drop of `tx` rolls it back.
    claim_commit(claim).map_err(|error| DbError::from(&error))?;
    tx.commit().map_err(|error| DbError::from(&write_storage(error)))?;
    Ok(enqueued)
}

/// The reads that run on reader connections, so that a stop round of the writer can interrupt them (spec section
/// 8.10). Each entry is added before the read's `BEGIN` and removed before its connection goes back to the pool.
#[derive(Default)]
pub(crate) struct Reads {
    next: u64,
    running: BTreeMap<u64, RunningRead>,
    /// The next reads of a test, in order: `true` is a read that a stop round stops before its first statement
    /// (`Database::script_reads_for_tests`).
    #[cfg(any(test, feature = "test-support"))]
    script: std::collections::VecDeque<bool>,
    /// The trace of each statement of the reads (`Database::trace_reads_for_tests`).
    #[cfg(any(test, feature = "test-support"))]
    trace: Option<fn(rusqlite::trace::TraceEvent<'_>)>,
}

struct RunningRead {
    handle: rusqlite::InterruptHandle,
    stopped: Arc<AtomicBool>,
    /// A read as a user (`Database::begin_user_read`): it is in the registry for its whole life, also between two
    /// statements, and `shutdown` ends it first.
    user: bool,
    /// The waker of a read as a user: a stop round and `shutdown` end the read through it also when no statement runs.
    on_stop: Option<SyncSender<crate::user_read::ReadMsg>>,
    /// True while a statement of a read as a user works (a prepare or a batch of steps): only then does a cancel
    /// interrupt the connection.
    section: bool,
    /// Set by a cancel that interrupted the work of a section (a read as a user).
    cancelled: Arc<AtomicBool>,
    /// Set by `shutdown` for a read as a user that it ends.
    shutdown: bool,
}

impl RunningRead {
    fn new(handle: rusqlite::InterruptHandle, stopped: Arc<AtomicBool>) -> RunningRead {
        RunningRead { handle, stopped, user: false, on_stop: None, section: false, cancelled: Arc::default(), shutdown: false }
    }
}

/// The registry of the reads that run, shared by the `Database` and its writer thread.
pub(crate) type ReadRegistry = Arc<Mutex<Reads>>;

impl Reads {
    /// Sets `stopped` and interrupts each read that runs, and wakes each read as a user; returns how many there were.
    fn stop_all(&self) -> usize {
        for read in self.running.values() {
            read.stopped.store(true, Ordering::SeqCst);
            read.handle.interrupt();
            if let Some(on_stop) = &read.on_stop {
                // A full queue has requests that the read serves next: it sees `stopped` at each one.
                let _ = on_stop.try_send(crate::user_read::ReadMsg::Stop);
            }
        }
        self.running.len()
    }

    /// Ends each read as a user (`shutdown`): it is marked, its statement is interrupted and it is woken.
    fn end_user_reads(&mut self) {
        for read in self.running.values_mut().filter(|read| read.user) {
            read.shutdown = true;
            read.stopped.store(true, Ordering::SeqCst);
            read.handle.interrupt();
            if let Some(on_stop) = &read.on_stop {
                let _ = on_stop.try_send(crate::user_read::ReadMsg::Shutdown);
            }
        }
    }

    /// Interrupts the statement of the read `entry` when one works now (a cancel of server code). A cancel when no
    /// statement works stops nothing and is not kept for the next statement.
    pub(crate) fn cancel(&mut self, entry: u64) {
        if let Some(read) = self.running.get_mut(&entry)
            && read.section
        {
            read.cancelled.store(true, Ordering::SeqCst);
            read.handle.interrupt();
        }
    }
}

/// The WAL ceiling of the writer (spec section 8.10, "A long read and the WAL").
struct WalCeiling {
    /// The `-wal` file of the database.
    path: PathBuf,
    ceiling: u64,
    /// The size above which the next stop round runs: 0 until the first round, then the size at the last round plus
    /// a quarter of the ceiling.
    next_round: u64,
    reads: ReadRegistry,
}

impl WalCeiling {
    /// Reads the size of the WAL file after a commit and runs a stop round when it is above the ceiling and above the
    /// mark of the last round.
    fn after_commit(&mut self) {
        let size = match std::fs::metadata(&self.path) {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => {
                tracing::error!(error = %error, wal = %self.path.display(), "the size of the WAL file cannot be read");
                return;
            }
        };
        if size <= self.ceiling {
            self.next_round = 0;
            return;
        }
        if size <= self.next_round {
            return;
        }
        let reads = match self.reads.lock() {
            Ok(reads) => reads.stop_all(),
            Err(poisoned) => poisoned.into_inner().stop_all(),
        };
        tracing::warn!(event = "reads_stopped", reads, wal_bytes = size, wal = %self.path.display(), "the WAL file is above its ceiling; the reads that run are stopped");
        self.next_round = size.saturating_add(self.ceiling / 4);
    }
}

/// A SQLite database: one writer thread for all writes, a small pool of reader connections for queries
/// (it opens more readers under load, and keeps at most `MAX_IDLE_READERS` idle).
///
/// [`Database::close`] stops the writer thread in order after the commands that are queued. [`Database::shutdown`],
/// and the drop, do the same, wait for the end of the writer thread and for the queries that hold a reader, and close
/// every reader.
pub struct Database {
    dir: PathBuf,
    /// The schema and the record layer of now; the writer thread holds the same cell and replaces both after an
    /// operation.
    served: Arc<Served>,
    pub(crate) writer: Sender<WriterCommand>,
    /// Taken by the first `shutdown`.
    writer_thread: Mutex<Option<JoinHandle<()>>>,
    /// The id of the writer thread: a call of the writer from it would wait for itself.
    writer_thread_id: std::thread::ThreadId,
    readers: Mutex<Vec<Reader>>,
    /// The sizes of the pool of readers (`Options::readers`).
    reader_sizes: Readers,
    /// The guard of the auth tables, once the auth crate gave it: each reader gets it before its next use.
    guard: OnceLock<AuthGuard>,
    /// Set by [`Database::user_changes_again`]; the writer reads it at its next write path.
    again: Arc<AtomicBool>,
    /// The readers that a query holds now, and whether `shutdown` has begun; `use_changed` wakes `shutdown` when the
    /// count goes down (and a test when `shutdown` begins).
    use_state: Mutex<ReaderUse>,
    use_changed: std::sync::Condvar,
    /// The reads that run on reader connections, for the stop rounds of the writer.
    reads: ReadRegistry,
    /// The hook timer and the limits of the writer: a raw read on a reader has the same clock and limit.
    timer: Arc<dyn HookTimer>,
    limits: HookLimits,
    /// The row limits of the reads (`Options::row_limits`).
    rows: RowLimits,
    /// The writer's clock (`Options::clock`), also for the job runner.
    clock: Arc<dyn Clock>,
    /// The seed source of a fresh seed run (`Options::seed`).
    seed: Option<Arc<SeedSource>>,
    /// The end of the writer thread, when it ended.
    life: Arc<WriterLife>,
    /// The wake of the job runner: the writer raises it (`Tools::wake_jobs`).
    wake: Arc<tokio::sync::watch::Sender<u64>>,
    /// The wake of the after runner: the writer raises it after a commit that wrote an `after` row (`finish_batch`).
    after_wake: Arc<tokio::sync::watch::Sender<u64>>,
    /// The last stamp that `Database::next_after_stamp` gave. It belongs to the database, so that the pools of one
    /// database (a `serve` replaces its pool at an operation) give stamps in one order.
    after_stamp: AtomicU64,
    /// The commit watch (`Database::commit_wake`): the writer sets it to the `_meta.seq` of a commit after `on_commit`,
    /// and to the new `_meta.seq` after a closure that moved it (a raise after changes with no `_seq`, `raise_unstamped`:
    /// a row change of the closure, a down, an uninstall, `Database::raise_horizon`).
    commit_wake: Arc<tokio::sync::watch::Sender<u64>>,
    /// The fallback count of the ids of jobs and operations when the system gives no random bytes; the writer thread holds
    /// the same count. It belongs to the database, so two databases of one process never share it.
    pub(crate) next_job: Arc<AtomicU64>,
    /// The owner role of the writer's function `ferrobase_owner_role()` (`Database::set_owner_role`).
    owner_role: OwnerRole,
    /// The read-only mode of the app (plan 9-1, ruling 14); the writer thread holds the same value.
    read_only: crate::ReadOnly,
    /// The checkpoint task of this database (ruling 30); `None` with SQLite's own checkpoint (test-support). It is joined
    /// after the writer thread ends, which drops the sender of its asks.
    checkpoint: Mutex<Option<crate::checkpoint::CheckpointTask>>,
    /// The value of `PRAGMA wal_autocheckpoint` that the open read back before the WAL hook went on (test-support).
    #[cfg(any(test, feature = "test-support"))]
    autocheckpoint_read_back: i32,
    /// The count of `Options::yjs_append_fault` since its mark (test-support); the writer thread holds the same count.
    #[cfg(any(test, feature = "test-support"))]
    yjs_fault: Arc<crate::yjs::FaultCount>,
    /// The statistics generation: the writer raises it after each optimize that analyzed a table (`optimize`), and a
    /// reader of an older generation is not reused (`Database::take_reader`). It belongs to the database: two databases
    /// of one process never share it.
    stats: Arc<AtomicU64>,
    /// The readers that `take_reader` opened (`Database::readers_opened_for_tests`).
    #[cfg(any(test, feature = "test-support"))]
    readers_opened: AtomicU64,
    /// [`Database::refuse_job_ends_for_tests`].
    #[cfg(any(test, feature = "test-support"))]
    refuse_job_ends: AtomicBool,
    /// The code source of the seat check and of the drain steps (`Database::attach_seat_code`); `None` until the binary
    /// attaches one. The drain runner holds the same cell.
    seat_code: Arc<Mutex<Option<crate::seat::SeatCodeSource>>>,
    /// The wake of the drain runner: the end of the read-only mode sends it (the writer has its own sender).
    drain_wake: mpsc::Sender<()>,
    /// The write guards of the Rust packages (`Database::write_guards`); the writer thread holds the same table, for the
    /// guards of a user's op inside a transaction.
    pub(crate) write_guards: crate::WriteGuards,
    /// The hold after the guards of a user's write (`Database::hold_after_guards_for_tests`).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) guard_hold: crate::write_guard::GuardHolds,
    /// The check of the reader of a user of the audit log (`Database::attach_audit_reader`); `None` until the auth service
    /// attaches one.
    pub(crate) audit_reader: Mutex<Option<crate::audit_read::AuditReaderCheck>>,
}

/// See `Database::use_state`.
#[derive(Default)]
struct ReaderUse {
    in_use: usize,
    closing: bool,
}

/// One reader that a query holds, counted in `Database::use_state` on every way out (also a panic of the query). `D` is
/// `&Database` for a read inside one call, and `Arc<Database>` for a read as a user, whose task owns it (ruling 8): the
/// drop counts the reader out before the `Arc` goes.
struct ReaderInUse<D: std::ops::Deref<Target = Database>> {
    database: D,
}

impl<D: std::ops::Deref<Target = Database>> ReaderInUse<D> {
    fn take(database: D) -> Self {
        database.lock_use().in_use += 1;
        ReaderInUse { database }
    }
}

impl<D: std::ops::Deref<Target = Database>> Drop for ReaderInUse<D> {
    fn drop(&mut self) {
        let mut state = self.database.lock_use();
        state.in_use -= 1;
        self.database.use_changed.notify_all();
    }
}

/// The reader of a read as a user, for the life of the read: taken from the pool (or opened), in the registry of the
/// reads that run from the start to the end, so that a stop round finds the read also between two statements. The drop
/// takes the read out of the registry, rolls its transaction back, gives the reader back to the pool (a reader whose
/// `ROLLBACK` failed is closed, not pooled), and then counts the reader out and lets the `Arc<Database>` go, in this
/// order (ruling 8).
pub(crate) struct ReaderLease {
    reader: Option<Reader>,
    entry: u64,
    stopped: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    /// After `reader`: a field is dropped after the body of `drop`, in the order of the fields.
    in_use: ReaderInUse<Arc<Database>>,
}

impl ReaderLease {
    /// The connection of the read; `None` only after the drop began.
    pub(crate) fn conn(&self) -> Option<&Connection> {
        self.reader.as_ref().map(|reader| &reader.conn)
    }

    /// The flags that a stop round and a cancel set.
    pub(crate) fn watch(&self) -> crate::user_read::Watch {
        crate::user_read::Watch { stopped: self.stopped.clone(), cancelled: self.cancelled.clone() }
    }

    /// True after a stop round or `shutdown` stopped the read.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// The registry of the reads of the database: a cancel interrupts through it.
    pub(crate) fn registry(&self) -> ReadRegistry {
        self.in_use.database.reads.clone()
    }

    /// True when `shutdown` ended the read.
    pub(crate) fn is_shutdown(&self) -> bool {
        lock_or_inner(&self.in_use.database.reads).running.get(&self.entry).is_some_and(|read| read.shutdown)
    }

    /// Marks the start (`true`) or the end (`false`) of the work of a statement, under the lock of the registry: a cancel
    /// interrupts only inside it. At the end, returns whether a cancel interrupted the work.
    pub(crate) fn section(&self, on: bool) -> bool {
        let mut reads = lock_or_inner(&self.in_use.database.reads);
        if let Some(read) = reads.running.get_mut(&self.entry) {
            read.section = on;
        }
        if on {
            self.cancelled.store(false, Ordering::SeqCst);
            false
        } else {
            self.cancelled.load(Ordering::SeqCst)
        }
    }
}

impl Drop for ReaderLease {
    fn drop(&mut self) {
        let database = &self.in_use.database;
        // Out of the registry before the end of the transaction: no round or cancel interrupts the `ROLLBACK`.
        lock_or_inner(&database.reads).running.remove(&self.entry);
        let Some(reader) = self.reader.take() else { return };
        if !reader.conn.is_autocommit()
            && let Err(error) = reader.conn.execute_batch("ROLLBACK")
        {
            tracing::error!(error = %chain_text(&error), "a read as a user cannot roll its transaction back; its reader is closed");
        }
        // A connection that failed to end its transaction is not safe to reuse; after `shutdown` began no reader is kept.
        if !reader.conn.is_autocommit() || database.lock_use().closing {
            return;
        }
        database.keep_reader(reader);
    }
}

/// The value of `mutex`; a value that a panic left is still whole here (a handle, a list of connections).
fn lock_or_inner<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The file of the database that [`Database::open`] opens in `dir`.
#[must_use]
pub fn database_file(dir: &Path) -> PathBuf {
    dir.join("data.sqlite")
}

fn db_path(dir: &Path) -> PathBuf {
    database_file(dir)
}

/// The WAL file of the database, next to it.
fn wal_path(dir: &Path) -> PathBuf {
    dir.join("data.sqlite-wal")
}

/// Opens the writer connection. It has the pragmas of `search::WRITER_PRAGMAS`, and `SQLITE_DBCONFIG_DEFENSIVE`
/// (spec 1d section 21.3): SQL on the writer cannot write, empty or drop a shadow table of a virtual table (only FTS5
/// writes the shadow tables of a search index), nor turn on `writable_schema`. Only the writer has it, not every
/// connection of `crate::connection`: `data reindex` drops and makes again the shadow tables on a connection of its own.
fn open_writer_connection(dir: &Path, scope: &ScopeFlag, owner: &OwnerRole) -> Result<Connection, OpenError> {
    std::fs::create_dir_all(dir).map_err(|source| OpenError::CreateDir { path: dir.to_path_buf(), source })?;
    let path = db_path(dir);
    let mut conn = crate::connection::open(&path).map_err(|source| OpenError::Open { path: path.clone(), source })?;
    crate::connection::limit_stored_values(&conn).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    // Before any statement: the insert trigger of `users` that the auth crate makes calls it (spec 5.5).
    crate::guard::register_scope_function(&conn, scope.clone()).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    // The last-owner triggers of the auth crate call it (plan mail-1b, ruling R19).
    crate::guard::register_owner_role_function(&conn, owner.clone()).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    // The trigger that tags a new user calls it.
    crate::guard::register_user_tag_function(&conn).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    // `CREATE TABLE IF NOT EXISTS` keeps a table of an older binary as it is. A table of the server whose shape
    // changed is checked first, before any write, so that an old data directory fails at open (and is left as
    // it was) and not at its first delete. A new file has no such table.
    for (table, column) in
        [("_tombstones", "version"), ("_writes", "reason"), ("_writes", "answer"), ("_writes", "created"), ("_route_codes", "proof")]
    {
        let old: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)
                    AND NOT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                [table, column],
                |r| r.get(0),
            )
            .map_err(|source| OpenError::Setup { path: path.clone(), source })?;
        if old {
            return Err(OpenError::OldDataDirectory { path, table, column });
        }
    }
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
         INSERT OR IGNORE INTO _meta (key, value) VALUES ('seq', 0);
         -- `version` is the `_version` of the deleted row: an insert of the id starts above it.
         CREATE TABLE IF NOT EXISTS _tombstones (
             collection TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL, version INTEGER NOT NULL,
             PRIMARY KEY (collection, id)
         ) STRICT, WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS _tombstones_seq ON _tombstones (collection, seq);
         CREATE INDEX IF NOT EXISTS _tombstones_at ON _tombstones (at);
         -- `field` and `reason` of a stored refusal give the same answer again (a `rejected` has both). `answer`
         -- is the answer of a job key as it was at its commit (JSON text: the records of a record write, the result of a
         -- transaction's callback): a run again of the job sees what the first run saw. `created` is, for a record
         -- write of a job key, the JSON array of the [collection, id] of the records that its creates made.
         CREATE TABLE IF NOT EXISTS _writes (
             user TEXT NOT NULL, key TEXT NOT NULL, hash BLOB NOT NULL,
             seq INTEGER, code TEXT, message TEXT, field TEXT, reason TEXT, answer TEXT, created TEXT, at INTEGER NOT NULL,
             PRIMARY KEY (user, key)
         ) STRICT, WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS _writes_at ON _writes (at);
         -- A new database starts at 0. A database of a binary before 2a has deletes without tombstones
         -- up to its current number: no delta may start below it.
         INSERT OR IGNORE INTO _meta (key, value) VALUES ('horizon', (SELECT value FROM _meta WHERE key = 'seq'));",
    )
    .map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::jobs::JOBS_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::drain::DRAINS_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    let redacted = crate::jobs::redact_failed_after(&conn).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    if redacted > 0 {
        tracing::info!(redacted, "the start removed the records of failed after runs");
    }
    conn.execute_batch(crate::kv::KV_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::route_codes::ROUTE_CODES_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::cron::CRON_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::packages::PACKAGES_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::package_lock::PACKAGE_LOCK_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::package_ops::PACKAGE_OPS_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::operator_runs::OPERATOR_RUNS_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::operator_upgrades::OPERATOR_UPGRADES_DDL)
        .map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::seeded::SEEDED_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::build_runs::PACKAGE_BUILDS_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::files::FILES_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::yjs::YJS_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(DEPARTURES_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(HORIZONS_DDL).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.execute_batch(crate::search::WRITER_PRAGMAS).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    // The id is made once, at creation: the OS gives random bytes only when the row is missing. The 8
    // random bytes are stored as the bits of an i64, as `_meta.value` is an INTEGER.
    let stored: Option<i64> = conn
        .query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |r| r.get(0))
        .optional()
        .map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    if stored.is_none() {
        let random = random_database_id().map_err(OpenError::Random)?;
        conn.execute("INSERT INTO _meta (key, value) VALUES ('database_id', ?1)", [random])
            .map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    }
    // A `with_writer` closure did not end: it may have changed rows with no `_seq` and no tombstone,
    // so the number moves up by 1 and the horizon follows it: no delta may start at the current number.
    let dirty: Option<i64> = conn
        .query_row("SELECT value FROM _meta WHERE key = ?1", [DIRTY], |r| r.get(0))
        .optional()
        .map_err(|source| OpenError::Setup { path: path.clone(), source })?;
    if dirty.is_some() {
        end_closure(&mut conn, true).map_err(|source| OpenError::Setup { path, source })?;
        tracing::warn!("a with_writer closure did not end before the last stop; the horizon is raised");
    }
    Ok(conn)
}

/// The mark of an open database (spec section 8.10, "How the server knows that a stop was not clean"). When the row
/// `open` of `_meta` is there, the last stop was not clean, and the transaction replaces the database id; then it
/// writes the row. With [`Durability::Normal`] the transaction commits with `synchronous = FULL`, so the row is on
/// the disk before the first commit of this run is published, and the connection changes to `NORMAL` after it. With
/// [`Durability::Off`] the two pragmas are left out; the mark works in the same way.
///
/// Returns the old and the new id when the id was replaced.
fn mark_open(conn: &mut Connection, durability: Durability) -> Result<Option<(u64, u64)>, OpenError> {
    let path = PathBuf::from(conn.path().unwrap_or_default());
    let setup = |source| OpenError::Setup { path: path.clone(), source };
    let normal = durability == Durability::Normal;
    if normal {
        conn.execute_batch("PRAGMA synchronous = FULL").map_err(setup)?;
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(setup)?;
    let unclean = tx.query_row("SELECT 1 FROM _meta WHERE key = 'open'", [], |_| Ok(())).optional().map_err(setup)?.is_some();
    let replaced = if unclean {
        Some(replace_id_in(&tx).map_err(|error| match error {
            DatabaseIdError::Storage(source) => setup(source),
            DatabaseIdError::Random(source) => OpenError::Random(source),
        })?)
    } else {
        None
    };
    tx.execute("INSERT OR REPLACE INTO _meta (key, value) VALUES ('open', 1)", []).map_err(setup)?;
    tx.commit().map_err(setup)?;
    if normal {
        conn.execute_batch("PRAGMA synchronous = NORMAL").map_err(setup)?;
    }
    Ok(replaced)
}

/// The setting of the writer connection after the mark: `synchronous` of `durability`, and `journal_size_limit` at
/// the WAL ceiling, so that SQLite cuts the WAL file back to it when the WAL starts again.
fn set_disk(conn: &Connection, durability: Durability, wal_ceiling: u64) -> Result<(), OpenError> {
    let synchronous = match durability {
        Durability::Normal => "NORMAL",
        Durability::Off => "OFF",
    };
    // A PRAGMA takes no bound value. The text is made from a `u64` of the server's settings, never from a value of a
    // user, so it is a number and nothing else.
    let limit = i64::try_from(wal_ceiling).unwrap_or(i64::MAX);
    conn.execute_batch(&format!("PRAGMA synchronous = {synchronous}; PRAGMA journal_size_limit = {limit};"))
        .map_err(|source| OpenError::Setup { path: PathBuf::from(conn.path().unwrap_or_default()), source })
}

/// The orderly stop of the writer: `synchronous = FULL`, so that the delete reaches the disk, and the row `open` goes.
fn mark_closed(conn: &Connection) -> Result<(), WriterError> {
    conn.execute_batch("PRAGMA synchronous = FULL; DELETE FROM _meta WHERE key = 'open';").map_err(WriterError::Storage)
}

/// A reader connection, its auth scope, whether it has the guard yet, and the triggers that it last read.
struct Reader {
    conn: Connection,
    scope: ScopeFlag,
    guarded: bool,
    triggers: TriggerMap,
    /// The statistics generation (`Database::stats`) when the reader was opened: SQLite loads `sqlite_stat1` into a
    /// connection when it reads the schema, and a later `ANALYZE` does not change the schema, so a reader of an older
    /// generation can plan with older statistics.
    stats: u64,
}

fn open_reader(dir: &Path, stats: u64) -> Result<Reader, OpenError> {
    let path = db_path(dir);
    let conn = crate::connection::open(&path).map_err(|source| OpenError::Reader { path: path.clone(), source })?;
    // Raw SQL of server code prepares each statement on a reader first (`Database::sql`): a write of `users` is prepared
    // with the insert trigger of the auth crate, which calls the scope function (spec 5.5).
    let scope = ScopeFlag::default();
    crate::guard::register_scope_function(&conn, scope.clone()).map_err(|source| OpenError::Reader { path: path.clone(), source })?;
    // The same for the update and delete triggers of `users` that call the owner role (ruling R19). A reader runs no
    // write, so its cell stays empty.
    crate::guard::register_owner_role_function(&conn, OwnerRole::default())
        .map_err(|source| OpenError::Reader { path: path.clone(), source })?;
    crate::guard::register_user_tag_function(&conn).map_err(|source| OpenError::Reader { path: path.clone(), source })?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON;").map_err(|source| OpenError::Reader { path, source })?;
    Ok(Reader { conn, scope, guarded: false, triggers: TriggerMap::default(), stats })
}

/// Puts the writer connection back in the state that the write path needs, after a `with_writer`
/// closure: no open transaction, the pragmas of `search::WRITER_PRAGMAS`, `SQLITE_DBCONFIG_DEFENSIVE`, and foreign
/// keys on (else cascades and set-null actions stop with no error). `Err` says what could not be restored.
fn restore_writer(conn: &Connection) -> Result<(), String> {
    if !conn.is_autocommit() {
        tracing::warn!("a closure on the writer thread left a transaction open; it is rolled back");
        conn.execute_batch("ROLLBACK").map_err(|e| format!("the open transaction does not roll back: {e}"))?;
    }
    crate::search::restore_write_pragmas(conn)?;
    let defensive =
        conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).map_err(|e| format!("the defensive setting cannot be read: {e}"))?;
    if !defensive {
        tracing::warn!("a closure on the writer thread turned the defensive setting off; it is turned on again");
        let now = conn
            .set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
            .map_err(|e| format!("the defensive setting cannot be turned on: {e}"))?;
        if !now {
            return Err("the defensive setting does not turn on".to_owned());
        }
    }
    let read = || {
        conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0)).map_err(|e| format!("PRAGMA foreign_keys cannot be read: {e}"))
    };
    if read()? == 1 {
        return Ok(());
    }
    tracing::warn!("a closure on the writer thread turned foreign keys off; they are turned on again");
    conn.execute_batch("PRAGMA foreign_keys = ON").map_err(|e| format!("foreign keys cannot be turned on: {e}"))?;
    match read()? {
        1 => Ok(()),
        found => Err(format!("foreign keys do not turn on (PRAGMA foreign_keys reads {found})")),
    }
}

/// The parts of the writer that the closure path of `with_writer` and of `operation` uses.
struct ClosureSide<'a> {
    capture: &'a Capture,
    guard: Option<AuthGuard>,
    scope: &'a ScopeFlag,
    again: &'a AtomicBool,
    on_user_changes: &'a (dyn Fn(Vec<UserChange>) + Send),
    /// The wake of the job runner (`Database::job_wake`).
    wake: &'a tokio::sync::watch::Sender<u64>,
    /// True with the controlled checkpoint: after the closure the WAL hook goes on again (a `wal_autocheckpoint` pragma of
    /// the closure would replace it).
    controlled: bool,
}

/// How the closure path ended.
enum ClosureEnd<R> {
    /// The marker could not be set: the closure did not run.
    NotRun(WriterError),
    /// The connection cannot be restored: the writer stops.
    Died,
    /// The closure ran: its result (or its panic), the end of the closure (the horizon and the marker), and `moved`:
    /// the `_meta.seq` after the closure when it is above the number before it (a raise of `end_closure`, or one that
    /// the closure made itself: a down, an uninstall, `Database::raise_horizon`), for the commit watch.
    Ran { ran: std::thread::Result<R>, raised: Result<(), WriterError>, moved: Option<u64> },
}

/// The closure path of the writer (`Database::with_writer`, `Database::operation`): `job` runs with change capture off,
/// between the marker of a closure and its end. `in_scope` runs `job` in the auth scope (an operation). After `job`, also
/// when it panicked, the connection is restored (`restore_writer`), the number moves up by 1 and the horizon rises to it
/// when `job` changed a row, `moved` holds the new number when `_meta.seq` went up (by that raise or by one that `job`
/// made itself, for the commit watch), the chain
/// of the authorizer is set again, the changes of `users` that `job` wrote go out, and the job runner wakes when `job`
/// wrote `_jobs`. The caller reads the columns.
fn closure_path<R>(conn: &mut Connection, side: &ClosureSide<'_>, in_scope: bool, job: impl FnOnce(&mut Connection) -> R) -> ClosureEnd<R> {
    let ClosureSide { capture, guard, scope, again, on_user_changes, wake, controlled } = *side;
    let auth = Auth { guard: guard.as_ref(), scope, again };
    // The closure's writes are not changes of clients: capture is off while it runs, and
    // anything recorded before it is dropped.
    capture.clear();
    capture.set_enabled(false);
    capture.take_unrecorded();
    capture.take_jobs_unrecorded();
    // The marker, in its own transaction before the closure: a crash before `end_closure`
    // leaves it, and the next open raises the horizon.
    if let Err(error) = conn.execute("INSERT OR REPLACE INTO _meta (key, value) VALUES (?1, 1)", [DIRTY]) {
        tracing::error!(error = %error, "the marker of a closure cannot be set; the closure does not run");
        capture.set_enabled(true);
        return ClosureEnd::NotRun(WriterError::Storage(error));
    }
    // The last change row before the closure: after it, the rows that its raw SQL added are given.
    let mark = changes_before(conn, auth);
    // The number before the closure: a raise that the closure makes itself (`raise_unstamped` after a down or in an
    // uninstall) is not a counted change, and the commit watch must still follow it.
    let seq_before = read_meta(conn, "seq");
    // The database id before the closure: a data step of a migration gives a new one (`replace_database_id_in`).
    let id_before = read_database_id(conn).ok();
    let ran = {
        let _scope = in_scope.then(|| scope.enter());
        std::panic::catch_unwind(AssertUnwindSafe(|| job(conn)))
    };
    if in_scope {
        // A statement that the scope let pass must not be found again in the cache outside it.
        conn.flush_prepared_statement_cache();
    }
    // In the scope: the guard refuses a pragma that sets a value, and the restore may set one.
    let restored = {
        let _scope = scope.enter();
        restore_writer(conn).and_then(|()| {
            if controlled {
                crate::checkpoint::take_control(conn).map_err(|e| format!("the controlled checkpoint cannot be set again: {e}"))?;
            }
            Ok(())
        })
    };
    if let Err(problem) = restored {
        // Serving clients on this connection would lose cascades or keep a transaction
        // open, so the writer stops: every later call gets its "stopped" error.
        tracing::error!(problem = %problem, "the writer connection cannot be restored after a closure; the writer stops");
        return ClosureEnd::Died;
    }
    capture.set_enabled(true);
    capture.clear();
    // The closure's row changes have no `_seq` and no tombstone: no delta may start at or
    // below the number before them, so the number moves up by 1 and the horizon rises to it
    // here, also when the closure panicked after a change. This runs on the writer thread
    // right after the closure and before any other command, so no batch commits in between.
    // The raise and the clear of the marker are one transaction; a crash before it leaves
    // the marker, and the next open raises (`open_writer_connection`).
    let changed = capture.take_unrecorded() > 0;
    let raised = end_closure(conn, changed).map(|_| ()).map_err(|error| {
        tracing::error!(error = %error, changed, "the closure's marker was not cleared");
        WriterError::Storage(error)
    });
    let moved = match (seq_before, read_meta(conn, "seq")) {
        (Ok(before), Ok(after)) => (after > before).then_some(after),
        (before, after) => {
            // With no number to compare, the watch takes the stored number when it can read it: a watch that wakes
            // with no change costs one read of each follow, and a watch behind `_meta.seq` would hide a raise.
            tracing::error!(before = ?before, after = ?after, "the number around a closure cannot be read");
            after.ok()
        }
    };
    // A closure that gave the database a new id (a data step: rows changed with no `_seq`, also when no counted row
    // changed and no audit row went) is a raise too: `on_raise` gets the number, so that the sync hub ends each feed and
    // each open Yjs room loads again with the server id of the new id (plan 2d-3 ruling 46).
    let id_changed = id_before.is_some_and(|before| read_database_id(conn).is_ok_and(|after| after != before));
    let moved = match moved {
        None if id_changed => read_meta(conn, "seq").ok(),
        moved => moved,
    };
    // The closure may have set another authorizer, or none: once the auth crate gave the guard, the chain is
    // set again with the guard as its layer (spec 5.5 of 1c; the chain of 3a). With no guard the chain stays
    // as the closures left it: a layer that a closure installed stays for later statements.
    if guard.is_some() {
        crate::guard::install_chain(conn, guard, scope);
    }
    // Raw SQL makes no commit, so the changes of `users` that its triggers wrote go now (ruling R-f).
    changes_after(conn, auth, mark, on_user_changes);
    // The runner finds a new row only after a wake, and raw SQL does not count the jobs that it adds: a closure that
    // wrote `_jobs` wakes it, also when the change rolled back (a wake with nothing due costs one claim).
    if capture.take_jobs_unrecorded() > 0 {
        wake.send_modify(|count| *count += 1);
    }
    ClosureEnd::Ran { ran, raised, moved }
}

/// The status of a closure after its columns were read: a panic, the error of the columns, or the end of the closure.
fn closure_status<R>(
    ran: std::thread::Result<R>,
    raised: Result<(), WriterError>,
    columns_read: rusqlite::Result<BTreeMap<CollectionName, Vec<String>>>,
    columns: &mut BTreeMap<CollectionName, Vec<String>>,
) -> Result<(), WriterError> {
    match (ran, columns_read) {
        (Err(payload), fresh) => {
            if let Ok(fresh) = fresh {
                *columns = fresh;
            }
            let message = panic_message(payload);
            tracing::error!(panic = %message, "a closure on the writer thread panicked");
            Err(WriterError::Panicked(message))
        }
        (Ok(_), Ok(fresh)) => {
            *columns = fresh;
            raised
        }
        (Ok(_), Err(error)) => Err(WriterError::Columns(error)),
    }
}

/// After a closure that moved `_meta.seq` (a raise of `end_closure`, or one that the closure made itself), the commit
/// watch takes the new number, so that it stays equal to `_meta.seq` as at open, and each follow that waits wakes and
/// meets the new horizon. Runs on the writer thread, after the commit of the raise and before the next command.
///
/// A raise is not a commit: `on_commit` does not get it, so no sync session takes the raised number as its own. A
/// commit frame of the raise would put a client's number at the horizon, and the rows that the closure changed (with
/// their old `_seq`) would never come. `on_raise` gets the number first, before any later commit: the sync hub ends each
/// live feed there, so that no later commit moves a client's number past the horizon while it holds the old rows. At its
/// next connect its number is below the horizon, and it reads in full.
fn wake_raised(on_raise: &(dyn Fn(u64) + Send), commit_wake: &tokio::sync::watch::Sender<u64>, moved: Option<u64>) {
    let Some(seq) = moved else { return };
    if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| on_raise(seq))) {
        tracing::error!(seq, panic = %panic_message(payload), "the on_raise callback panicked");
    }
    commit_wake.send_replace(seq);
}

/// What the trim keeps, and for how long (`Options`).
struct Retention {
    tombstones: Duration,
    write_keys: Duration,
    failed_jobs: Duration,
}

/// Reads the watch set of `_horizons` again after a closure or an operation, which can change the table (an uninstall
/// deletes the watches of the package's collections and ends its other watches): a stale set would keep making the
/// departures and the retention floors of a removed watch. When the read fails, the writer keeps the set that it has: a
/// stale set keeps rows longer and makes more departures, and loses none.
fn reload_watches(conn: &Connection, watched: &mut Arc<WatchSet>) {
    match WatchSet::load(conn) {
        Ok(set) => *watched = Arc::new(set),
        Err(error) => tracing::error!(error = %error, "the watch set cannot be read again after a closure; the writer keeps its set"),
    }
}

/// Trims at most once in the interval, before a write. A clock that went back trims at once (harmless: the
/// horizon only rises).
fn trim_when_due(conn: &mut Connection, last_trim: &mut Option<i64>, now: i64, retention: &Retention, watched: &WatchSet) {
    if last_trim.is_none_or(|last| now < last || now - last >= millis(TRIM_INTERVAL)) {
        *last_trim = Some(now);
        if let Err(error) = trim(conn, now, retention, watched) {
            // The write still runs: a late trim keeps old tombstones longer, which is safe.
            tracing::error!(error = %error, "the trim failed");
        }
    }
}

/// The rows of `sqlite_stat1`; 0 when the table does not exist (no `ANALYZE` ran yet).
fn stat_rows(conn: &Connection) -> rusqlite::Result<u64> {
    let tables: i64 =
        conn.query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'sqlite_stat1'", [], |row| row.get(0))?;
    if tables == 0 {
        return Ok(0);
    }
    let rows: i64 = conn.query_row("SELECT count(*) FROM sqlite_stat1", [], |row| row.get(0))?;
    Ok(u64::try_from(rows).unwrap_or(0))
}

/// A row of statistics: table, index, statistics. A row of `sqlite_stat4` has its columns in the third field after the
/// word `sample`, which no `stat` text of `sqlite_stat1` starts with (it starts with a number).
type StatRow = (String, Option<String>, Option<String>);

/// The content of `sqlite_stat1` and of `sqlite_stat4` (the bundled SQLite builds with `SQLITE_ENABLE_STAT4`, so
/// `ANALYZE` can change the samples of an index only); empty for a table that does not exist.
fn statistics(conn: &Connection) -> rusqlite::Result<Vec<StatRow>> {
    let mut rows = Vec::new();
    if stat_rows(conn)? == 0 {
        return Ok(rows);
    }
    let mut stat1 = conn.prepare("SELECT tbl, idx, stat FROM sqlite_stat1 ORDER BY tbl, idx, stat")?;
    for row in stat1.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))? {
        rows.push(row?);
    }
    let stat4: i64 =
        conn.query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'sqlite_stat4'", [], |row| row.get(0))?;
    if stat4 > 0 {
        let mut samples = conn.prepare(
            "SELECT tbl, idx, 'sample ' || neq || ' ' || nlt || ' ' || ndlt || ' ' || hex(sample) FROM sqlite_stat4 ORDER BY 1, 2, 3",
        )?;
        for row in samples.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))? {
            rows.push(row?);
        }
    }
    Ok(rows)
}

/// The tables that have a row in one of the two contents of the statistics and not in the other.
fn changed_tables(before: &[StatRow], after: &[StatRow]) -> usize {
    let before: BTreeSet<&StatRow> = before.iter().collect();
    let after: BTreeSet<&StatRow> = after.iter().collect();
    before.symmetric_difference(&after).map(|(table, _, _)| table).collect::<BTreeSet<_>>().len()
}

/// `PRAGMA optimize` on the writer (design 9 of plan user-sql-read), outside a write batch: it writes only
/// `sqlite_stat1`, which the change capture does not see (no preupdate hook and no trigger runs on it), so it makes no
/// change row, no sequence number and no commit. `analysis_limit` bounds the rows that `ANALYZE` reads per index.
///
/// The mask `0x10002` checks every table, not only those that this connection's planner marked: the writer seldom plans
/// the reads, so the default mask would re-analyze almost nothing after the first run. A debug pass (`0x10003`) first
/// lists the `ANALYZE` statements that the run would make; when it lists one, the run follows. When the run changed
/// `sqlite_stat1` or `sqlite_stat4`, `generation` goes up, so that no pooled reader plans with the statistics of before
/// (`Database::take_reader`).
///
/// It runs in the auth scope: it is the writer's own work, not server code, and the guard refuses a pragma that sets a
/// value and an `ANALYZE` of a private table. No statement is cached, so nothing that the scope let pass is found again
/// outside it.
fn optimize(conn: &Connection, scope: &ScopeFlag, generation: &AtomicU64, reason: OptimizeReason) -> rusqlite::Result<OptimizeReport> {
    let started = Instant::now();
    let stat_rows_before = stat_rows(conn)?;
    let growth = matches!(reason, OptimizeReason::Growth);
    let tables_analyzed = {
        let _scope = scope.enter();
        conn.execute_batch("PRAGMA analysis_limit = 1000")?;
        let planned = {
            let mut debug = conn.prepare("PRAGMA optimize = 0x10003")?;
            let mut rows = debug.query([])?;
            rows.next()?.is_some()
        };
        if planned {
            // SQLite writes no statistics for an empty table, so each pass lists it again. The run compares the
            // statistics, so that such a table does not close the pooled readers each time and is not counted.
            let before = statistics(conn)?;
            conn.execute_batch("PRAGMA optimize = 0x10002")?;
            let changed = changed_tables(&before, &statistics(conn)?);
            if changed > 0 {
                generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            changed
        } else {
            0
        }
    };
    let changed = tables_analyzed > 0;
    let stat_rows_after = stat_rows(conn)?;
    let duration = started.elapsed();
    macro_rules! log_optimize {
        ($level:ident) => {
            tracing::$level!(
                event = "sql_optimize",
                reason = reason.as_str(),
                duration_ms = millis(duration),
                tables_analyzed,
                stat_rows_before,
                stat_rows_after,
                "sql_optimize"
            )
        };
    }
    // A growth check comes with each 1,000 changed rows and mostly finds nothing to do.
    if growth && !changed {
        log_optimize!(debug);
    } else {
        log_optimize!(info);
    }
    Ok(OptimizeReport { stat_rows_before, stat_rows_after, tables_analyzed, duration })
}

/// Why the writer runs `optimize`: the field `reason` of its log event.
#[derive(Clone, Copy)]
enum OptimizeReason {
    /// A call of `Database::optimize_now`: the server makes it after its migrations, but an owner can make it at any
    /// time, so the reason does not say `start`.
    Now,
    Daily,
    Growth,
}

impl OptimizeReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Daily => "daily",
            Self::Growth => "growth",
        }
    }
}

/// Runs `optimize` after a commit once the changed rows since the last check reach [`OPTIMIZE_GROWTH_ROWS`]. After the
/// commit, so that the statistics cover the rows of the write, and before its answer, so that the caller's next read
/// plans with them. The count is of changed rows that the capture has already: a `count(*)` would read whole tables, and
/// the 10x rule of SQLite decides which table it analyzes again.
fn optimize_when_grown(conn: &Connection, (scope, generation): (&ScopeFlag, &AtomicU64), changed: &mut usize) {
    if *changed < OPTIMIZE_GROWTH_ROWS {
        return;
    }
    *changed = 0;
    if let Err(error) = optimize(conn, scope, generation, OptimizeReason::Growth) {
        // The write is committed and its answer still goes out: old statistics give plans that are still correct.
        tracing::error!(error = %error, reason = OptimizeReason::Growth.as_str(), "the optimize failed");
    }
}

/// Runs `optimize` at most once in [`OPTIMIZE_INTERVAL`], before a write. A clock that went back runs it at once.
fn optimize_when_due(conn: &Connection, (scope, generation): (&ScopeFlag, &AtomicU64), last_optimize: &mut i64, now: i64) {
    if now < *last_optimize || now - *last_optimize >= millis(OPTIMIZE_INTERVAL) {
        *last_optimize = now;
        if let Err(error) = optimize(conn, scope, generation, OptimizeReason::Daily) {
            // The write still runs: old statistics give the plans of yesterday, which are still correct.
            tracing::error!(error = %error, "the optimize failed");
        }
    }
}

/// Sends the commit `seq` of the capture's changes to `on_commit`, then moves the commit watch to `seq`. The commit
/// is done: a failing listener must not turn it into an error, and the watch moves also after a panic of the listener.
fn publish(
    capture: &Capture,
    feed: &Feed<'_>,
    schema: &Schema,
    (on_commit, commit_wake): (&(dyn Fn(Arc<Commit>) + Send), &tokio::sync::watch::Sender<u64>),
    seq: u64,
    (origin, authority): (&Origin, HookAuthority),
) {
    let raw = capture.take();
    let changes = to_changes(raw, schema, feed.tables, feed.columns);
    let commit = Arc::new(Commit { seq, changes, origin: origin.clone(), authority });
    if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| on_commit(commit))) {
        tracing::error!(seq, panic = %panic_message(payload), "the on_commit callback panicked");
    }
    commit_wake.send_replace(seq);
}

/// After a batch or a transaction the connection must have no open transaction: each end rolls back or commits,
/// and a transaction that stays open (a failed `ROLLBACK`) would hold the next write in it. Returns whether it had
/// to close one, which is a defect of an end path: the `error` event `transaction_left_open` names the request.
/// `Err` when the transaction stays open after one more `ROLLBACK`.
fn close_open_transaction(conn: &Connection, request_id: &str) -> Result<bool, String> {
    if conn.is_autocommit() {
        return Ok(false);
    }
    tracing::error!(event = "transaction_left_open", request_id = %request_id, "an end path left its transaction open on the writer connection; it is rolled back");
    conn.execute_batch("ROLLBACK").map_err(|e| format!("the open transaction does not roll back: {e}"))?;
    if conn.is_autocommit() { Ok(true) } else { Err("the transaction stays open after ROLLBACK".into()) }
}

/// The state of the writer thread beside its connection: the WAL ceiling, the scope flag of the 1c guard, and the flag
/// that asks for the user changes again.
struct WriterSide {
    wal: WalCeiling,
    scope: ScopeFlag,
    again: Arc<AtomicBool>,
    /// The cell of `Database::served`: an operation replaces its values before the swap.
    served: Arc<Served>,
    /// The sender of `Database::commit_wake`.
    commit_wake: Arc<tokio::sync::watch::Sender<u64>>,
    /// The live watches of `_horizons` at open; each `watch` replaces them.
    watched: WatchSet,
    /// The fallback count of the job ids: `Database::next_job`.
    next_job: Arc<AtomicU64>,
    /// The read-only mode of the app (`Database::read_only`): the writer turns it on, and refuses each write while it is on.
    read_only: crate::ReadOnly,
    /// The asks of the controlled checkpoint (ruling 30); `None` with SQLite's own checkpoint (test-support).
    checkpoint: Option<crate::checkpoint::Asker>,
    /// The count of `Options::yjs_append_fault` since its mark (test-support).
    #[cfg(any(test, feature = "test-support"))]
    yjs_fault: Arc<crate::yjs::FaultCount>,
    /// The sender of `Database::after_wake`.
    after_wake: Arc<tokio::sync::watch::Sender<u64>>,
    /// The statistics generation (`Database::stats`): the writer raises it after an optimize that analyzed a table.
    stats: Arc<AtomicU64>,
    /// The write guards of the Rust packages (`Database::write_guards`).
    guards: crate::WriteGuards,
    /// The wake of the drain runner (`drain_runner`): after a command that accepted a delete, and at the start when
    /// `_drains` has a row.
    drain_wake: mpsc::Sender<()>,
}

fn writer_loop(
    mut conn: Connection,
    mut schema: Arc<Schema>,
    mut columns: BTreeMap<CollectionName, Vec<String>>,
    commands: mpsc::Receiver<WriterCommand>,
    options: Options,
    wake: &tokio::sync::watch::Sender<u64>,
    side: WriterSide,
) -> WriterEnd {
    #[cfg(any(test, feature = "test-support"))]
    let WriterSide {
        mut wal,
        scope,
        again,
        served,
        commit_wake,
        watched,
        next_job,
        read_only,
        checkpoint,
        yjs_fault,
        after_wake,
        stats,
        guards,
        drain_wake,
    } = side;
    #[cfg(not(any(test, feature = "test-support")))]
    let WriterSide {
        mut wal,
        scope,
        again,
        served,
        commit_wake,
        watched,
        next_job,
        read_only,
        checkpoint,
        after_wake,
        stats,
        guards,
        drain_wake,
    } = side;
    // The `after` hooks of the current generation and the stamp of their set (`Database::set_after_hooks`): none until
    // the pool publishes its set.
    let mut after_hooks: (u64, Arc<AfterSet>) = (0, Arc::new(AfterSet::default()));
    let mut watched = Arc::new(watched);
    #[cfg(any(test, feature = "test-support"))]
    let Options {
        on_commit,
        on_raise,
        on_rules,
        tombstone_retention,
        write_key_retention,
        failed_job_retention,
        clock,
        durability: _,
        wal_ceiling: _,
        readers: _,
        row_limits: _,
        hook_limits,
        max_change_bytes,
        drain_chunk_rows,
        drain_runner: _,
        hook_timer,
        request_fault,
        on_user_changes,
        mut packages,
        seed,
        on_yjs_append,
        yjs_append_fault,
        mut yjs_append_hold,
        on_checkpoint: _,
        checkpoint_gate: _,
        checkpoint: _,
        checkpoint_busy_timeout_ms: _,
        checkpoint_restart_wait_ms: _,
        on_checkpoint_busy: _,
    } = options;
    #[cfg(not(any(test, feature = "test-support")))]
    let (
        Options {
            on_commit,
            on_raise,
            on_rules,
            tombstone_retention,
            write_key_retention,
            failed_job_retention,
            clock,
            durability: _,
            wal_ceiling: _,
            readers: _,
            row_limits: _,
            hook_limits,
            max_change_bytes,
            drain_chunk_rows,
            drain_runner: _,
            hook_timer,
            on_user_changes,
            mut packages,
            seed,
            on_yjs_append,
        },
        request_fault,
    ) = (options, None::<RequestFault>);
    // The test-support fault of `yjs_append`: true for the transaction that it rolls back.
    #[cfg(any(test, feature = "test-support"))]
    let yjs_fault_hit = || yjs_append_fault.is_some_and(|fault| yjs_fault.hit(fault.nth));
    #[cfg(not(any(test, feature = "test-support")))]
    let yjs_fault_hit = || false;
    // The guard of the auth tables, once `guard_auth` gave it.
    let mut guard: Option<AuthGuard> = None;
    let retention = Retention { tombstones: tombstone_retention, write_keys: write_key_retention, failed_jobs: failed_job_retention };
    // The answer of an orderly stop; `None` when the loop ends in any other way, which leaves the mark of an open
    // database (spec section 8.10).
    let mut shutdown = None;
    // True when the loop ends because the writer cannot serve on its connection any more.
    let mut died = false;
    // Set by a transaction that accepted a delete as a drain (`accept_drain`).
    let drain_mark = AtomicBool::new(false);
    // A drain that an earlier run left: the runner continues it.
    match crate::drain::oldest(&conn) {
        Ok(Some(_)) => drain_mark.store(true, std::sync::atomic::Ordering::SeqCst),
        Ok(None) => {}
        Err(error) => {
            tracing::error!(error = %error, "the table of the drains was not read at the start; a drain that waits starts at the next accept");
        }
    }
    // `marks` is set when the guard comes.
    let mut tools = Tools {
        drain_chunk: drain_chunk_rows,
        drain_mark: &drain_mark,
        limits: hook_limits,
        timer: &hook_timer,
        fault: request_fault.as_ref(),
        clock: &clock,
        seed: seed.as_deref(),
        next_job: &next_job,
        wake,
        after_wake: &after_wake,
        marks: None,
        guards: &guards,
    };
    // The time of the last trim; `None` until the first, so the first write batch trims.
    let mut last_trim: Option<i64> = None;
    // The time of the last `PRAGMA optimize`: the open, so that a database whose owner runs `optimize_now` after its
    // migrations (the server's start) runs no second one at its first write, and a database that no one optimizes runs
    // its first one a day after the open.
    let mut last_optimize: i64 = clock.now_ms();
    // The changed rows since the last growth check (`optimize_when_grown`).
    let mut changed_since_check: usize = 0;
    let capture = Capture::capped(max_change_bytes);
    capture.install(&conn);
    let triggers = TriggerMap::default();
    // The values that the schema fixes (fact B7 of plan 4c): an operation replaces each of them, and `columns`, before
    // its swap. The capture's hook sees every table; `tables` and `columns` map its changes to collections.
    let mut tables = table_names(&schema);
    let mut file_fields = crate::files::refs::file_fields(&schema);
    let mut yjs_fields = crate::yjs::yjs_fields(&schema);
    // The number of the generation of the writer (`Served::stamp`).
    let mut stamp = served.stamp.load(std::sync::atomic::Ordering::SeqCst);
    // The number of the newest commit that `on_commit` got: `_meta.seq` at open (the watch holds it now), then the number
    // of each commit. A raise moves `_meta.seq` and not this. A write with no net change, or with no op, answers this
    // number: each sync session gets a `commit` frame of it, so a client that settles at `seq >= answer` settles; an
    // answer of a raised number would wait for the next real commit.
    let mut published: u64 = *commit_wake.borrow();
    loop {
        // After each command, and so after each commit of the writer connection (a record write, a transaction, a store
        // write, a small transaction, the commits of the open): the frame count of the last commit asks the checkpoint task
        // (ruling 30). The ask never waits.
        if let Some(asker) = &checkpoint {
            asker.after_commit();
        }
        // After a command that accepted a delete (its commit is done), and one time at the start. With no runner
        // (`Options::drain_runner`), no one receives.
        if drain_mark.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = drain_wake.send(());
        }
        let Ok(command) = commands.recv() else { break };
        // The read-only mode (plan 9-1, ruling 14): the one check of each write of the app, at the one place that commits.
        let command = if read_only.is_on() {
            match command.refuse_read_only() {
                Some(command) => command,
                None => {
                    tracing::debug!("a write was refused: the app is read-only");
                    continue;
                }
            }
        } else {
            command
        };
        #[cfg(any(test, feature = "test-support"))]
        if command.writes() {
            read_only.hold_if_armed(command.kind());
        }
        match command {
            WriterCommand::EnterReadOnly { reply } => {
                // Each command before this one has ended, so no batch is in progress: from here on each write is refused.
                read_only.turn_on();
                let answer = read_seq(&conn).map_err(WriterError::Seq);
                tracing::info!(seq = ?answer.as_ref().ok(), "the app is read-only now");
                let _ = reply.send(answer);
            }
            // An empty batch with a key runs the path below: its key must hold its answer (spec 2a section 9).
            WriterCommand::Write(write) if write.is_empty() => {
                let _ = write.reply.send(Ok(Written { seq: published, records: Vec::new() }));
            }
            WriterCommand::Write(write) => {
                let WriteCommand {
                    authority,
                    origin,
                    ops,
                    key,
                    mut session,
                    records,
                    claim,
                    mark,
                    decided,
                    read,
                    expect,
                    also,
                    events,
                    seat,
                    span,
                    reply,
                } = *write;
                let _entered = span.enter();
                // The hub decided its guards under another generation (an operation swapped the server code since): the
                // write is not run and not stored; the client sends it again under the new generation (I1 of the review
                // of Task 12 of plan 4c).
                if decided.is_some_and(|decided| decided != stamp) {
                    drop(session);
                    tracing::debug!(request_id = %origin.request_id, "a write decided under an older generation is refused as busy");
                    let _ = reply.send(Err(WriteError::Busy));
                    continue;
                }
                let mark = match mark_row(authority.user(), (mark.as_ref(), origin.mark.as_ref()), guard.as_ref(), &scope) {
                    Ok(mark) => mark,
                    Err(error) => {
                        drop(session);
                        let _ = reply.send(Err(error));
                        continue;
                    }
                };
                if claim.as_ref().is_some_and(|claim| !claim.begin()) {
                    // The caller ended while the write waited: it does not run, and its session ends here.
                    drop(session);
                    tracing::debug!(request_id = %origin.request_id, "the caller of a write ended before the writer reached it; the write does not run");
                    let _ = reply.send(Err(WriteError::ServerError("the caller ended before the writer reached its write".into())));
                    continue;
                }
                // A test can hold a batch here, after the writer took its claim and before its check and its ops.
                #[cfg(any(test, feature = "test-support"))]
                read_only.hold_if_armed("write_begun");
                let now = clock.now_ms();
                trim_when_due(&mut conn, &mut last_trim, now, &retention, &watched);
                optimize_when_due(&conn, (&scope, &stats), &mut last_optimize, now);
                // A change from before this batch must never reach this batch's commit.
                capture.clear();
                let feed = Feed {
                    capture: &capture,
                    tables: &tables,
                    columns: &columns,
                    file_fields: &file_fields,
                    yjs_fields: &yjs_fields,
                    auth_triggers: auth_triggers(guard),
                    access: packages.as_ref(),
                    triggers: &triggers,
                    watched: &watched,
                    audit: schema.audit(),
                    after: &after_hooks.1,
                };
                let auth = Auth { guard: guard.as_ref(), scope: &scope, again: &again };
                let changes_from = changes_before(&conn, auth);
                let run = Run {
                    authority: &authority,
                    origin: &origin,
                    ops,
                    expect: &expect,
                    read: &read,
                    at: now,
                    key: key.as_ref(),
                    records,
                    claim: claim.as_deref(),
                    mark,
                    also,
                    events,
                    seat,
                };
                let result = write_batch(&mut conn, &schema, &feed, tools, run, session.as_deref_mut());
                if let Err(problem) = close_open_transaction(&conn, &origin.request_id) {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a batch; the writer stops");
                    died = true;
                    break;
                }
                let answer = match result {
                    Ok((Applied::Replayed(seq), records)) => {
                        // Empty for a client key; the records as they were at the commit for a job key (`write_batch`).
                        capture.clear();
                        Ok(Written { seq, records })
                    }
                    Ok((Applied::Unchanged(current), records)) => {
                        capture.clear();
                        // The number of the last commit, not `_meta.seq`: after a raise they differ (`published`). The key
                        // stores the same number, so a repeat gets it too.
                        let seq = current.min(published);
                        if let Some(keyed) = &key {
                            match job_answer(Some(keyed), &records) {
                                Ok(answer) => store_unchanged(&mut conn, keyed, seq, answer.as_deref(), now),
                                // Not stored: a run again runs the batch again, which has no net change again.
                                Err(error) => tracing::error!(error = %error, "the answer of a job write key was not stored"),
                            }
                        }
                        Ok(Written { seq, records })
                    }
                    Ok((Applied::Committed(seq), records)) => {
                        let commit_of = (&origin, HookAuthority::of(&authority));
                        changed_since_check = changed_since_check.saturating_add(capture.recorded());
                        publish(&capture, &feed, &schema, (&*on_commit, &commit_wake), seq, commit_of);
                        published = seq;
                        wal.after_commit();
                        Ok(Written { seq, records })
                    }
                    Err(error) => {
                        capture.clear();
                        if let (Some(Keyed { user, key, hash, .. }), true) = (&key, error.is_decided()) {
                            store_refusal(&mut conn, user, key, hash, now, &error);
                        }
                        // A conflict ran no op, and the caller sends the write again with the same claim: the next
                        // attempt must be able to begin it (plan dav-4, Task 3d).
                        if let (WriteError::WriteConflict { .. }, Some(claim)) = (&error, claim.as_deref()) {
                            claim.unbegin();
                        }
                        Err(error)
                    }
                };
                // After the commit and its listeners: the changes of `users` that the batch's triggers wrote (ruling R-f).
                changes_after(&conn, auth, changes_from, &*on_user_changes);
                optimize_when_grown(&conn, (&scope, &stats), &mut changed_since_check);
                // The session ends with its batch, before the answer goes out.
                drop(session);
                let _ = reply.send(answer);
            }
            WriterCommand::DrainNext { reply } => {
                let _ = reply.send(crate::drain::oldest(&conn).map_err(write_storage));
            }
            WriterCommand::DrainStep { id, mut session, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                capture.clear();
                let feed = Feed {
                    capture: &capture,
                    tables: &tables,
                    columns: &columns,
                    file_fields: &file_fields,
                    yjs_fields: &yjs_fields,
                    auth_triggers: auth_triggers(guard),
                    access: packages.as_ref(),
                    triggers: &triggers,
                    watched: &watched,
                    audit: schema.audit(),
                    after: &after_hooks.1,
                };
                let auth = Auth { guard: guard.as_ref(), scope: &scope, again: &again };
                let changes_from = changes_before(&conn, auth);
                let ran = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    drain_batch(&mut conn, &schema, &feed, tools, (&id, now), session.as_deref_mut())
                }));
                if let Err(problem) = close_open_transaction(&conn, "drain") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a drain step; the writer stops");
                    died = true;
                    break;
                }
                let answer = match ran {
                    Ok(Ok(DrainRun { step, commit: Some((seq, origin)) })) => {
                        publish(&capture, &feed, &schema, (&*on_commit, &commit_wake), seq, (&origin, HookAuthority::Full));
                        published = seq;
                        wal.after_commit();
                        Ok(step)
                    }
                    Ok(Ok(DrainRun { step, commit: None })) => {
                        capture.clear();
                        Ok(step)
                    }
                    Ok(Err(error)) => {
                        capture.clear();
                        Err(error)
                    }
                    Err(payload) => {
                        capture.clear();
                        let message = panic_message(payload);
                        tracing::error!(panic = %message, "a drain step panicked; it rolled back");
                        // Counted as a storage error of the step: a step that panics each time must not stay for ever.
                        if crate::drain::tried(&conn, &id).is_ok_and(|tries| tries >= crate::drain::DRAIN_STEP_TRIES)
                            && crate::drain::remove(&conn, &id).is_ok()
                        {
                            tracing::error!(event = "drain_failed", id = %id, code = "storage", "a drain step panicked at each try; the drain is removed, and the row stays");
                            Ok(DrainStep::Failed { code: "storage".to_string() })
                        } else {
                            Err(WriteError::Storage(format!("the drain step panicked: {message}")))
                        }
                    }
                };
                changes_after(&conn, auth, changes_from, &*on_user_changes);
                // The session ends with its step, before the answer goes out.
                drop(session);
                let _ = reply.send(answer);
            }
            WriterCommand::Enqueue { origin, job, claim, unless_running, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                let new_id = || crate::jobs::new_job_id(now, seed.as_deref(), &next_job);
                let answer = enqueue_alone(&mut conn, &origin, &job, now, claim.as_deref(), new_id, unless_running);
                if answer.as_ref().is_ok_and(|enqueued| enqueued.added) {
                    tools.wake_jobs(1);
                }
                if let Err(problem) = close_open_transaction(&conn, &origin.request_id) {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after an enqueue; the writer stops");
                    died = true;
                    break;
                }
                let _ = reply.send(answer);
            }
            WriterCommand::Kv { op, claim, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                let answer = kv_alone(&mut conn, &op, now, claim.as_deref());
                if let Err(problem) = close_open_transaction(&conn, "kv") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a key-value write; the writer stops");
                    died = true;
                    break;
                }
                let _ = reply.send(answer);
            }
            WriterCommand::Code { op, claim, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                let answer = code_alone(&mut conn, &op, now, claim.as_deref());
                if let Err(problem) = close_open_transaction(&conn, "code") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a code write; the writer stops");
                    died = true;
                    break;
                }
                let _ = reply.send(answer);
            }
            WriterCommand::Cron { op, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                let answer = cron_alone(&mut conn, &op, now, seed.as_deref(), &next_job);
                if matches!(answer, Ok(crate::cron::CronAnswer::Fired(true) | crate::cron::CronAnswer::Ran(Some(true)))) {
                    tools.wake_jobs(1);
                }
                if let Err(problem) = close_open_transaction(&conn, "cron") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a schedule change; the writer stops");
                    died = true;
                    break;
                }
                let _ = reply.send(answer);
            }
            WriterCommand::Files { op, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                let answer = files_alone(&mut conn, &schema, &op, now);
                if let Err(problem) = close_open_transaction(&conn, "files") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a write on the files; the writer stops");
                    died = true;
                    break;
                }
                let _ = reply.send(answer);
            }
            WriterCommand::Yjs { op, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                let append = matches!(*op, crate::yjs::YjsOp::Append(_));
                let fault = append && yjs_fault_hit();
                #[cfg(any(test, feature = "test-support"))]
                let hold = if append { yjs_append_hold.take() } else { None };
                #[cfg(not(any(test, feature = "test-support")))]
                let hold = None;
                let answer = crate::yjs::yjs_alone(&mut conn, &schema, *op, now, fault, hold);
                // The store writes only `_yjs_` tables: no change of a record to send.
                capture.clear();
                if let Err(problem) = close_open_transaction(&conn, "yjs") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a write of the Yjs store; the writer stops");
                    died = true;
                    break;
                }
                // A store commit grows the WAL as a record commit does (fact B1): the ceiling sees it.
                if answer.is_ok() {
                    wal.after_commit();
                }
                let _ = reply.send(answer);
            }
            WriterCommand::Watch { package, watches, span, reply } => {
                let _entered = span.enter();
                // The caller checked the address and the schema that it was served; the writer checks again against its
                // own schema, which an operation can have replaced since.
                let answer = crate::departures::check(&schema, &watches, &|_| true)
                    .and_then(|()| crate::departures::store(&mut conn, &package, &watches));
                if let Err(problem) = close_open_transaction(&conn, "watch") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a watch; the writer stops");
                    died = true;
                    break;
                }
                // The set of the table after the commit: the next commit writes the departures of each live watch.
                let answer = answer.map(|set| watched = Arc::new(set));
                let _ = reply.send(answer);
            }
            WriterCommand::Audit { provided, stamp, span, reply } => {
                let _entered = span.enter();
                // The schema of the writer, not the one that the caller read: an operation can have replaced it. Each batch
                // reads the set once, from `schema`, so a batch runs with the old set or with the new one, never both.
                let current = schema.audit().stamp();
                let answer = if stamp < current {
                    tracing::debug!(
                        event = "audit_install_stale",
                        stamp,
                        current,
                        "audit_install_stale: the audit entries of an older generation are not installed; the newer set stays"
                    );
                    Ok(false)
                } else {
                    schema.audit_with(&provided, stamp).map(|audit| {
                        let changed = !audit.same_entries(schema.audit());
                        let mut next = (*schema).clone();
                        next.set_audit(audit);
                        schema = Arc::new(next);
                        served.install((schema.clone(), packages.clone()));
                        // After the install: a feed that its client opens again reads the new rule of `audit`.
                        if changed && let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(&on_rules)) {
                            tracing::error!(panic = %panic_message(payload), "the on_rules callback panicked");
                        }
                        true
                    })
                };
                let _ = reply.send(answer);
            }
            WriterCommand::AfterHooks { set, stamp, span } => {
                let _entered = span.enter();
                // Sets can arrive out of order (as the audit sets): an older set never replaces a newer one. Each commit
                // reads the set once, in its `Feed`, so a commit runs with the old set or with the new one, never both.
                let current = after_hooks.0;
                if stamp < current {
                    tracing::debug!(
                        event = "after_hooks_stale",
                        stamp,
                        current,
                        "after_hooks_stale: the after hooks of an older generation are not installed; the newer set stays"
                    );
                } else {
                    after_hooks = (stamp, set);
                }
            }
            WriterCommand::StoreRefusal { keyed, error, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                let Keyed { user, key, hash, .. } = &keyed;
                store_refusal(&mut conn, user, key, hash, now, &error);
                let answer = match lookup_key(&conn, user, key) {
                    Ok(Some(stored)) => match replay(stored, hash) {
                        Ok(Applied::Replayed(seq) | Applied::Committed(seq) | Applied::Unchanged(seq)) => {
                            Ok(Written { seq, records: Vec::new() })
                        }
                        Err(stored) => Err(stored),
                    },
                    // Not stored (the failure is logged): the refusal still answers this write.
                    Ok(None) | Err(_) => Err(error),
                };
                let _ = reply.send(answer);
            }
            WriterCommand::Transaction(command) => {
                let TransactionCommand { origin, authority, mut session, requests, begun, ended, span, js_cpu } = *command;
                let _entered = span.enter();
                let now = clock.now_ms();
                trim_when_due(&mut conn, &mut last_trim, now, &retention, &watched);
                optimize_when_due(&conn, (&scope, &stats), &mut last_optimize, now);
                capture.clear();
                let feed = Feed {
                    capture: &capture,
                    tables: &tables,
                    columns: &columns,
                    file_fields: &file_fields,
                    yjs_fields: &yjs_fields,
                    auth_triggers: auth_triggers(guard),
                    access: packages.as_ref(),
                    triggers: &triggers,
                    watched: &watched,
                    audit: schema.audit(),
                    after: &after_hooks.1,
                };
                let auth = Auth { guard: guard.as_ref(), scope: &scope, again: &again };
                let changes_from = changes_before(&conn, auth);
                let open = Open { origin: &origin, authority, session: session.as_mut(), requests, begun, ended, js_cpu, at: now };
                let end = serve_transaction(&mut conn, &schema, &feed, tools, open);
                if let Err(problem) = close_open_transaction(&conn, &origin.request_id) {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a transaction; the writer stops");
                    died = true;
                    break;
                }
                // The answer goes out after the growth check, as for a batch.
                let answer = match end {
                    Ended::Committed { seq, reply, appended } => {
                        // Published before the answer, as for a batch: the owner sees the commit after `on_commit` ran.
                        // The session lives until then, as for a batch.
                        changed_since_check = changed_since_check.saturating_add(capture.recorded());
                        publish(&capture, &feed, &schema, (&*on_commit, &commit_wake), seq, (&origin, authority));
                        published = seq;
                        wal.after_commit();
                        // The store notice runs only after the commit (ruling 14).
                        if !appended.is_empty()
                            && let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(|| on_yjs_append(&appended)))
                        {
                            tracing::error!(panic = %panic_message(payload), "the on_yjs_append callback panicked");
                        }
                        drop(session);
                        Some((reply, seq))
                    }
                    Ended::Unchanged { seq, reply } => {
                        capture.clear();
                        drop(session);
                        // The number of the last commit, as for a batch with no net change (`published`).
                        Some((reply, seq.min(published)))
                    }
                    Ended::RolledBack => {
                        capture.clear();
                        drop(session);
                        None
                    }
                };
                changes_after(&conn, auth, changes_from, &*on_user_changes);
                optimize_when_grown(&conn, (&scope, &stats), &mut changed_since_check);
                if let Some((reply, seq)) = answer {
                    let _ = reply.send(TxReply::Committed(seq));
                }
            }
            WriterCommand::Sql(command) => {
                let _entered = command.span.enter();
                if command.claim.as_ref().is_some_and(|claim| !claim.begin()) {
                    tracing::debug!(request_id = %command.origin.request_id, "the caller of a raw write ended before the writer reached it; the statement does not run");
                    let ended = WriteError::ServerError("the caller ended before the writer reached its statement".into());
                    let _ = command.reply.send(Err(DbError::from(&ended)));
                    continue;
                }
                let now = clock.now_ms();
                trim_when_due(&mut conn, &mut last_trim, now, &retention, &watched);
                optimize_when_due(&conn, (&scope, &stats), &mut last_optimize, now);
                capture.clear();
                let feed = Feed {
                    capture: &capture,
                    tables: &tables,
                    columns: &columns,
                    file_fields: &file_fields,
                    yjs_fields: &yjs_fields,
                    auth_triggers: auth_triggers(guard),
                    access: packages.as_ref(),
                    triggers: &triggers,
                    watched: &watched,
                    audit: schema.audit(),
                    after: &after_hooks.1,
                };
                let auth = Auth { guard: guard.as_ref(), scope: &scope, again: &again };
                let changes_from = changes_before(&conn, auth);
                let result = run_sql_command(&mut conn, &schema, &feed, tools, &command, now);
                // A statement that the progress handler stopped leaves its transaction open; `run_sql_command` drops
                // (rolls back) it. This check holds the writer to that before the next command.
                if let Err(problem) = close_open_transaction(&conn, &command.origin.request_id) {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a raw statement; the writer stops");
                    died = true;
                    break;
                }
                let answer = match result {
                    Ok((Some(seq), rows)) => {
                        // Raw SQL needs full authority (spec section 6.5).
                        let commit_of = (&command.origin, HookAuthority::Full);
                        changed_since_check = changed_since_check.saturating_add(capture.recorded());
                        publish(&capture, &feed, &schema, (&*on_commit, &commit_wake), seq, commit_of);
                        published = seq;
                        wal.after_commit();
                        Ok((Some(seq), rows))
                    }
                    Ok((None, rows)) => {
                        capture.clear();
                        Ok((None, rows))
                    }
                    Err(error) => {
                        capture.clear();
                        Err(error)
                    }
                };
                changes_after(&conn, auth, changes_from, &*on_user_changes);
                optimize_when_grown(&conn, (&scope, &stats), &mut changed_since_check);
                let _ = command.reply.send(answer);
            }
            WriterCommand::Run { job, span, done } => {
                let _entered = span.enter();
                let side = ClosureSide {
                    capture: &capture,
                    guard,
                    scope: &scope,
                    again: &again,
                    on_user_changes: &*on_user_changes,
                    wake,
                    controlled: checkpoint.is_some(),
                };
                let status = match closure_path(&mut conn, &side, false, job) {
                    ClosureEnd::NotRun(error) => Err(error),
                    ClosureEnd::Died => {
                        let _ = done.send(Err(WriterError::Stopped));
                        died = true;
                        break;
                    }
                    // The closure may have made or changed tables, also when it panicked after that.
                    ClosureEnd::Ran { ran, raised, moved } => {
                        wake_raised(&*on_raise, &commit_wake, moved);
                        closure_status(ran, raised, load_columns(&conn, &schema), &mut columns)
                    }
                };
                reload_watches(&conn, &mut watched);
                let _ = done.send(status);
            }
            WriterCommand::Operation { job, next, swap, span, done } => {
                let _entered = span.enter();
                let side = ClosureSide {
                    capture: &capture,
                    guard,
                    scope: &scope,
                    again: &again,
                    on_user_changes: &*on_user_changes,
                    wake,
                    controlled: checkpoint.is_some(),
                };
                let status = match closure_path(&mut conn, &side, true, job) {
                    ClosureEnd::NotRun(error) => Err(error),
                    ClosureEnd::Died => {
                        // The writer stops; nothing is installed and the swap does not run.
                        let _ = done.send(Err(WriterError::Stopped));
                        died = true;
                        break;
                    }
                    ClosureEnd::Ran { ran: Ok(true), raised, moved } => {
                        // The work committed its transaction: the database now has the tables of `next`, so each
                        // value that the schema fixes follows it (fact B7), also when the end of the closure failed.
                        let NextGeneration { schema: next_schema, access } = *next;
                        let next_schema = Arc::new(next_schema);
                        match load_columns(&conn, &next_schema) {
                            Ok(fresh) => columns = fresh,
                            Err(error) => {
                                // The new tables cannot be mapped to their collections: a writer that served on would
                                // lose their changes with no error. It stops; the next start reads the columns again.
                                tracing::error!(error = %error, "the columns of the new schema cannot be read after an operation committed; the writer stops");
                                let _ = done.send(Err(WriterError::Stopped));
                                died = true;
                                break;
                            }
                        }
                        schema = next_schema;
                        tables = table_names(&schema);
                        file_fields = crate::files::refs::file_fields(&schema);
                        yjs_fields = crate::yjs::yjs_fields(&schema);
                        packages = access;
                        served.install((schema.clone(), packages.clone()));
                        // A write that the hub decided before this point carries an older number: it is refused below.
                        stamp = served.stamp.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        // The commit watch wakes each follow that waits, so that it sees the new schema (fix round 2 of
                        // mail-1b Task 6). The operation made no commit: the watch keeps its number, or takes the new
                        // `_meta.seq` when the work raised (a row change, a down, an uninstall).
                        commit_wake.send_modify(|_| {});
                        // On the writer thread, before the next command: no command sees the old values after it. The
                        // swap runs before the raise: a socket that the swap closes (4005) does not get the close of
                        // the raise, and a socket that the swap keeps does.
                        let swapped = std::panic::catch_unwind(AssertUnwindSafe(swap));
                        wake_raised(&*on_raise, &commit_wake, moved);
                        match swapped {
                            Ok(()) => raised,
                            Err(payload) => {
                                let message = panic_message(payload);
                                tracing::error!(panic = %message, "the swap of an operation panicked");
                                // Both causes go back: the caller must know that the swap did not complete.
                                let before = raised.err().map_or_default(|error| format!("{error}; "));
                                Err(WriterError::Panicked(format!("{before}the swap panicked: {message}")))
                            }
                        }
                    }
                    // The work gave `Err` (its transaction rolled back) or panicked: nothing is installed and the swap
                    // does not run. A work that changed a row and then panicked still raised.
                    ClosureEnd::Ran { ran, raised, moved } => {
                        wake_raised(&*on_raise, &commit_wake, moved);
                        closure_status(ran, raised, load_columns(&conn, &schema), &mut columns)
                    }
                };
                reload_watches(&conn, &mut watched);
                let _ = done.send(status);
            }
            WriterCommand::Trim { span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                last_trim = Some(now);
                let _ = reply.send(trim(&mut conn, now, &retention, &watched).map_err(WriterError::Storage));
            }
            WriterCommand::Optimize { span, reply } => {
                let _entered = span.enter();
                last_optimize = clock.now_ms();
                let _ = reply.send(optimize(&conn, &scope, &stats, OptimizeReason::Now).map_err(WriterError::Storage));
            }
            WriterCommand::System { in_scope, quiet_unchanged, kind, caller, first, ops, also, seat, cause, span, reply } => {
                // The origin of the commit event: its `after` hooks see the caller as their `user`.
                let commit_origin = plain_origin(caller.as_ref());
                let _entered = span.enter();
                let now = clock.now_ms();
                capture.clear();
                let feed = Feed {
                    capture: &capture,
                    tables: &tables,
                    columns: &columns,
                    file_fields: &file_fields,
                    yjs_fields: &yjs_fields,
                    auth_triggers: auth_triggers(guard),
                    access: packages.as_ref(),
                    triggers: &triggers,
                    watched: &watched,
                    audit: schema.audit(),
                    after: &after_hooks.1,
                };
                let auth = Auth { guard: guard.as_ref(), scope: &scope, again: &again };
                let changes_from = changes_before(&conn, auth);
                let ran = {
                    let _scope = in_scope.then(|| scope.enter());
                    std::panic::catch_unwind(AssertUnwindSafe(|| {
                        let actor = (quiet_unchanged, kind, caller);
                        system_batch(&mut conn, &schema, &feed, tools, (first, ops, also, now), (seat, cause), actor)
                    }))
                };
                // A statement that the scope let pass must not be found again in the cache outside it.
                conn.flush_prepared_statement_cache();
                if let Err(problem) = close_open_transaction(&conn, "system") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a system write; the writer stops");
                    died = true;
                    break;
                }
                let answer = match ran {
                    Ok(Ok((seq, committed))) => {
                        if committed {
                            let commit_of = (&commit_origin, HookAuthority::Full);
                            changed_since_check = changed_since_check.saturating_add(capture.recorded());
                            publish(&capture, &feed, &schema, (&*on_commit, &commit_wake), seq, commit_of);
                            published = seq;
                            wal.after_commit();
                            Ok(seq)
                        } else {
                            capture.clear();
                            // The number of the last commit, as for a batch with no net change (`published`).
                            Ok(seq.min(published))
                        }
                    }
                    Ok(Err(error)) => {
                        capture.clear();
                        Err(error)
                    }
                    Err(payload) => {
                        capture.clear();
                        let message = panic_message(payload);
                        tracing::error!(panic = %message, "a system write panicked; it rolled back");
                        Err(WriteError::Storage(format!("the system write panicked: {message}")))
                    }
                };
                changes_after(&conn, auth, changes_from, &*on_user_changes);
                optimize_when_grown(&conn, (&scope, &stats), &mut changed_since_check);
                let _ = reply.send(answer);
            }
            WriterCommand::Offboard { actor, caller, first, plan, ops, also, span, reply } => {
                let _entered = span.enter();
                let now = clock.now_ms();
                capture.clear();
                let feed = Feed {
                    capture: &capture,
                    tables: &tables,
                    columns: &columns,
                    file_fields: &file_fields,
                    auth_triggers: auth_triggers(guard),
                    access: packages.as_ref(),
                    triggers: &triggers,
                    watched: &watched,
                    audit: schema.audit(),
                    after: &after_hooks.1,
                    yjs_fields: &yjs_fields,
                };
                // The origin of the commit and of its `after` rows (ruling F9, as corrected; see the publish below). The
                // source `Offboard` lets a hook tell this commit from other server writes (`ctx.origin`).
                let commit_origin = Origin { source: WriteSource::Offboard, ..plain_origin(caller.as_ref()) };
                let auth = Auth { guard: guard.as_ref(), scope: &scope, again: &again };
                let changes_from = changes_before(&conn, auth);
                // A statement that an earlier command prepared outside the scope must not run in it.
                conn.flush_prepared_statement_cache();
                let ran = {
                    let _scope = scope.enter();
                    std::panic::catch_unwind(AssertUnwindSafe(|| {
                        let actors = (tools, &scope, actor, &commit_origin);
                        offboard_batch(&mut conn, &schema, &feed, actors, (first, plan, ops, also, now))
                    }))
                };
                // A statement that the scope let pass must not be found again in the cache outside it.
                conn.flush_prepared_statement_cache();
                if let Err(problem) = close_open_transaction(&conn, "offboard") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after an offboard write; the writer stops");
                    died = true;
                    break;
                }
                let answer = match ran {
                    Ok(Ok(OffboardEnd::Committed(seq))) => {
                        // The delete ran no `beforeCommit` hook. Its `after` hooks run after the commit (ruling F9, as
                        // corrected): the listener uses the current generation. The delete writes in the auth scope and
                        // through the offboard steps, with no rule of a user. The caller of R44 (`offboard_write_by`)
                        // is the caller of the origin, so the hooks get `user` = that caller. The CLI, a seed,
                        // `auth.admin.remove` and a self-delete give no caller, so the hooks get `user` = null.
                        let commit_of = (&commit_origin, HookAuthority::Full);
                        changed_since_check = changed_since_check.saturating_add(capture.recorded());
                        publish(&capture, &feed, &schema, (&*on_commit, &commit_wake), seq, commit_of);
                        published = seq;
                        wal.after_commit();
                        Ok(Some(seq))
                    }
                    Ok(Ok(OffboardEnd::Unchanged(seq))) => {
                        capture.clear();
                        Ok(Some(seq.min(published)))
                    }
                    Ok(Ok(OffboardEnd::DryRun)) => {
                        capture.clear();
                        Ok(None)
                    }
                    Ok(Err(error)) => {
                        capture.clear();
                        Err(error)
                    }
                    Err(payload) => {
                        capture.clear();
                        let message = panic_message(payload);
                        tracing::error!(panic = %message, "an offboard write panicked; it rolled back");
                        Err(WriteError::Storage(format!("the offboard write panicked: {message}")))
                    }
                };
                changes_after(&conn, auth, changes_from, &*on_user_changes);
                optimize_when_grown(&conn, (&scope, &stats), &mut changed_since_check);
                let _ = reply.send(answer);
            }
            WriterCommand::Guard { guard: given, done } => {
                crate::guard::install_chain(&conn, Some(given), &scope);
                guard = Some(given);
                tools.marks = Some((given.marks_table, &scope));
                // Each row that is in the table: a stop, or an effect of auth that failed, left it (review 15, item 1).
                let auth = Auth { guard: Some(&given), scope: &scope, again: &again };
                let _ = done.send(drain_alone(&conn, auth, Some(0), &*on_user_changes).map_err(WriterError::Storage));
            }
            WriterCommand::Jobs { command, span, reply } => {
                let _entered = span.enter();
                let answer = crate::jobs::serve(&mut conn, clock.now_ms(), command);
                if let Err(problem) = close_open_transaction(&conn, "jobs") {
                    tracing::error!(problem = %problem, "the writer connection keeps a transaction open after a job command; the writer stops");
                    died = true;
                    break;
                }
                let _ = reply.send(answer);
            }
            WriterCommand::Shutdown { reply } => {
                shutdown = Some(reply);
                break;
            }
            #[cfg(any(test, feature = "test-support"))]
            WriterCommand::StopUnclean => break,
            #[cfg(any(test, feature = "test-support"))]
            WriterCommand::PanicForTests => panic!("a test killed the writer thread"),
        }
    }
    if let Some(reply) = shutdown {
        // In the scope: the guard refuses a pragma that sets a value, and the mark sets `synchronous`.
        let closed = {
            let _scope = scope.enter();
            mark_closed(&conn)
        };
        if let Err(error) = &closed {
            tracing::error!(error = %chain_text(error), "the mark of an open database was not removed; the next open replaces the database id");
        }
        drop(capture);
        drop(conn);
        let _ = reply.send(closed);
    }
    if died { WriterEnd::Died } else { WriterEnd::Closed }
}

/// The source of a query that reads the table of `name` as it is, aliased [`ROW_ALIAS`].
fn plain_source(name: &CollectionName) -> String {
    // The table name comes from a validated schema name, so it is safe as a quoted identifier.
    format!("\"{}\" AS {ROW_ALIAS}", name.table())
}

/// The bound value of a `LIMIT ?`. A limit above `i64::MAX` is `i64::MAX`: no table has that many rows.
pub(super) fn sql_limit(limit: usize) -> Scalar {
    Scalar::Int(i64::try_from(limit).unwrap_or(i64::MAX))
}

/// The rows of the condition's source (the table of `name` or a derived table of it, aliased
/// [`ROW_ALIAS`]) for which its SQL holds, in its order, at most `limit` of them (a bound value).
/// The statement of `select_rows` and its bound values: the columns of the condition (`ReadColumns::names`) and
/// `_version`, the condition, its order, and `LIMIT ?` (a bound value) when there is a limit.
fn select_statement(condition: &Condition<'_>, limit: Option<usize>) -> Result<(String, Vec<Scalar>), QueryError> {
    let Condition { source, sql, params, order_by, columns, .. } = condition;
    // Each name is a key of the validated schema (`ReadColumns`), so it is safe as a quoted identifier.
    let columns: Vec<String> = columns.names().iter().map(|f| format!("{ROW_ALIAS}.\"{f}\"")).collect();
    let mut params = params.clone();
    let limit = match limit {
        Some(limit) => {
            params.push(sql_limit(limit));
            " LIMIT ?"
        }
        None => "",
    };
    Ok((format!("SELECT {}, {ROW_ALIAS}.\"_version\" FROM {source} WHERE {sql} ORDER BY {order_by}{limit}", columns.join(", ")), params))
}

pub(crate) fn select_rows(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    limit: Option<usize>,
) -> Result<Vec<Row>, QueryError> {
    let (text, params) = select_statement(condition, limit)?;
    let mut out = Vec::new();
    each_row(conn, name, condition, &text, &params, |row| {
        out.push(row);
        Ok(())
    })?;
    Ok(out)
}

/// The rows of the condition, as `select_rows` with `limit`, while the sum of their stored bytes (`stored_bytes`) is
/// at most `max_bytes`. Each row is measured on its raw columns before it is copied: the first row that does not fit is
/// not copied, and the stop names its id and its bytes. The rows are not projected.
pub(crate) fn select_rows_within(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    limit: usize,
    max_bytes: std::num::NonZeroU64,
) -> Result<RowsWithin, QueryError> {
    let (text, params) = select_statement(condition, Some(limit))?;
    // The selected fields, then `_version`: every column that the statement copies.
    let columns = condition.columns.names().len() + 1;
    let id_column = condition
        .columns
        .names()
        .iter()
        .position(|field| *field == "id")
        .ok_or_else(|| QueryError::Internal(format!("collection \"{name}\" has no id field")))?;
    let (mut rows, mut stop, mut sum) = (Vec::new(), None, 0_u64);
    each_row_measured(
        conn,
        name,
        condition,
        &text,
        &params,
        |raw| {
            let bytes = stored_bytes(raw, columns)?;
            match sum.checked_add(bytes) {
                Some(next) if next <= max_bytes.get() => {
                    sum = next;
                    Ok(true)
                }
                _ => {
                    stop = Some(ByteStop { next: raw_row_id(raw, id_column)?, next_bytes: bytes });
                    Ok(false)
                }
            }
        },
        |row| {
            rows.push(row);
            Ok(())
        },
    )?;
    Ok(RowsWithin { rows, stop })
}

/// The stored bytes of the first `columns` columns of a raw row: the byte length of a TEXT or a BLOB, 8 for an INTEGER
/// or a REAL, 0 for NULL. It reads each `ValueRef`, so it copies no value.
fn stored_bytes(raw: &rusqlite::Row<'_>, columns: usize) -> Result<u64, QueryError> {
    use rusqlite::types::ValueRef;
    let mut sum = 0_u64;
    for index in 0..columns {
        let bytes = match raw.get_ref(index).map_err(storage)? {
            ValueRef::Null => 0,
            ValueRef::Integer(_) | ValueRef::Real(_) => 8,
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        };
        sum = sum.saturating_add(bytes);
    }
    Ok(sum)
}

/// The id of a raw row, read from its `id` column.
fn raw_row_id(raw: &rusqlite::Row<'_>, index: usize) -> Result<RowId, QueryError> {
    match raw.get_ref(index).map_err(storage)? {
        rusqlite::types::ValueRef::Text(bytes) => {
            std::str::from_utf8(bytes).map(RowId::from).map_err(|cause| QueryError::Storage(format!("a stored id is not UTF-8: {cause}")))
        }
        _ => Err(QueryError::Storage("a stored id is not text".into())),
    }
}

/// Runs a statement whose columns are the columns of `condition` (`ReadColumns::names`, in that order), then
/// `_version`, and gives each row to `each` in the statement's order. An error of `each` stops the read and is the result.
fn each_row(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    text: &str,
    params: &[Scalar],
    each: impl FnMut(Row) -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    each_row_measured(conn, name, condition, text, params, |_| Ok(true), each)
}

/// `each_row` with a measure step: `measure` reads the raw columns of each row before the row is copied. When it gives
/// `false`, the read stops before that row and the row is not copied. An error of `measure` or `each` stops the read and
/// is the result.
fn each_row_measured(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    text: &str,
    params: &[Scalar],
    mut measure: impl FnMut(&rusqlite::Row<'_>) -> Result<bool, QueryError>,
    mut each: impl FnMut(Row) -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    let mut statement = conn.prepare(text).map_err(storage)?;
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter())).map_err(storage)?;
    let columns = condition.columns.columns();
    while let Some(raw) = rows.next().map_err(storage)? {
        if !measure(raw)? {
            break;
        }
        let mut row = Row::new();
        for (index, (field, spec)) in columns.iter().enumerate() {
            let value = Value::from_stored(&spec.field_type, raw.get_ref(index).map_err(storage)?)
                .map_err(|e| QueryError::Storage(format!("collection \"{name}\", field \"{field}\": {}", chain_text(&e))))?;
            row.insert((*field).to_string(), value);
        }
        let version: i64 = raw.get(columns.len()).map_err(storage)?;
        row.insert("_version".into(), Value::Int(version));
        each(row)?;
    }
    Ok(())
}

/// The statement of one chunk of an id query and its bound values: the rows of the condition whose id is
/// one of `ids` (bound values), in id order, with no limit. `query_ids` and a forward node of an
/// expansion read with it.
fn ids_statement(condition: &Condition<'_>, ids: &[&RowId]) -> Result<(String, Vec<Scalar>), QueryError> {
    let marks = vec!["?"; ids.len()].join(", ");
    let mut chunk = Condition { sql: format!("({}) AND {ROW_ALIAS}.\"id\" IN ({marks})", condition.sql), ..condition.clone() };
    chunk.params.extend(ids.iter().map(|id| Scalar::Text(id.to_string())));
    select_statement(&chunk, None)
}

/// The statement of one chunk of a children query (spec section 6.4) and its bound values: the rows of
/// the condition whose `field` is one of `parents` (bound values), numbered within each parent in id
/// order, at most `cap + 1` for each parent (a bound value), ordered by parent, then id. The rule is in
/// the inner `WHERE`, before `ROW_NUMBER`, so a row that the user may not read is never counted. A row
/// numbered `cap + 1` only marks its parent capped. `field` is a relation field of the condition's
/// collection, checked by the caller, so it is safe as a quoted identifier.
fn children_statement(condition: &Condition<'_>, field: &str, parents: &[&RowId], cap: usize) -> Result<(String, Vec<Scalar>), QueryError> {
    let Condition { source, sql, params, columns, .. } = condition;
    // Each name is a key of the validated schema (`ReadColumns`), so it is safe as a quoted identifier.
    let inner: Vec<String> = columns.names().iter().map(|f| format!("{ROW_ALIAS}.\"{f}\"")).collect();
    let outer: Vec<String> = columns.names().iter().map(|f| format!("\"{f}\"")).collect();
    let marks = vec!["?"; parents.len()].join(", ");
    let mut params = params.clone();
    params.extend(parents.iter().map(|id| Scalar::Text(id.to_string())));
    params.push(Scalar::Int(i64::try_from(cap.saturating_add(1)).unwrap_or(i64::MAX)));
    let text = format!(
        "SELECT {}, \"_version\" FROM (SELECT {}, {ROW_ALIAS}.\"_version\", ROW_NUMBER() OVER (PARTITION BY {ROW_ALIAS}.\"{field}\" ORDER BY {ROW_ALIAS}.\"id\" COLLATE BINARY) AS \"__n\" FROM {source} WHERE ({sql}) AND {ROW_ALIAS}.\"{field}\" IN ({marks})) WHERE \"__n\" <= ? ORDER BY \"{field}\" COLLATE BINARY, \"id\" COLLATE BINARY",
        outer.join(", "),
        inner.join(", ")
    );
    Ok((text, params))
}

/// A row as `authority` may see it (`Collection::project` for a user); full authority and a collection that
/// hides no field (`Collection::hides_fields`) give the row as it is.
pub(crate) fn project_row(collection: &Collection, authority: &Authority, row: Row) -> Row {
    match authority {
        Authority::User(user) if collection.hides_fields() => collection.project(&row, user),
        Authority::User(_) | Authority::Full => row,
    }
}

/// The rows of the condition whose id is one of `ids` (distinct, in byte order), projected for `user`,
/// in id order. The ids are bound in chunks of [`ID_CHUNK`]. Each row goes to `keep` as it is read; an
/// error of `keep` stops the read.
pub(crate) fn rows_by_ids(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    authority: &Authority,
    ids: &[&RowId],
    mut keep: impl FnMut(&Row) -> Result<(), QueryError>,
) -> Result<Vec<Row>, QueryError> {
    let mut rows = Vec::new();
    for chunk in ids.chunks(ID_CHUNK) {
        let (text, params) = ids_statement(condition, chunk)?;
        each_row(conn, name, condition, &text, &params, |row| {
            let row = project_row(condition.definition, authority, row);
            keep(&row)?;
            rows.push(row);
            Ok(())
        })?;
    }
    Ok(rows)
}

/// The rows of the condition whose `field` is one of `parents` (distinct, in byte order), at most `cap`
/// for each parent (the first by id), projected for `user`, in id order; and the parents with more, in id
/// order. The parents are bound in chunks of [`ID_CHUNK`]. Each kept row goes to `keep` as it is read; an
/// error of `keep` stops the read.
fn read_children(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    authority: &Authority,
    (field, cap): (&str, usize),
    parents: &[&RowId],
    mut keep: impl FnMut(&Row) -> Result<(), QueryError>,
) -> Result<(Vec<Row>, Vec<RowId>), QueryError> {
    let (mut rows, mut capped) = (Vec::new(), Vec::new());
    for chunk in parents.chunks(ID_CHUNK) {
        let (text, params) = children_statement(condition, field, chunk, cap)?;
        // The rows come by parent, then id: count the rows of the current parent.
        let mut current: (Option<RowId>, usize) = (None, 0);
        each_row(conn, name, condition, &text, &params, |row| {
            let parent = link_value(&row, field);
            if current.0 != parent {
                current = (parent.clone(), 0);
            }
            current.1 += 1;
            if current.1 > cap {
                capped.extend(parent);
                return Ok(());
            }
            let row = project_row(condition.definition, authority, row);
            keep(&row)?;
            rows.push(row);
            Ok(())
        })?;
    }
    rows.sort_by(|a, b| row_id(a).cmp(&row_id(b)));
    Ok((rows, capped))
}

/// Checks that `field` is a relation field of `owner` with no read rule, to `target` when it is given.
/// `path` names the expand path in the refusal.
fn check_link_field(owner: &Collection, field: &str, target: Option<&CollectionName>, path: &str) -> Result<(), QueryError> {
    let refused = |error: ExpandError| Err(QueryError::InvalidExpand(error));
    let Some(definition) = owner.fields.get(field) else {
        return refused(ExpandError::NotARelation { path: path.to_string(), segment: field.to_string() });
    };
    let FieldType::Relation { target: points_to, .. } = &definition.field_type else {
        return refused(ExpandError::NotARelation { path: path.to_string(), segment: field.to_string() });
    };
    if target.is_some_and(|target| target != points_to) {
        return refused(ExpandError::WrongTarget { path: path.to_string(), segment: field.to_string() });
    }
    if definition.read.is_some() {
        return refused(ExpandError::HiddenLink { path: path.to_string(), field: field.to_string() });
    }
    Ok(())
}

/// Checks that `field` of the child collection `owner` (named `name`) is the first column of an index, so
/// that a children query seeks and never scans. `path` names the expand path in the refusal.
fn check_back_index(owner: &Collection, name: &CollectionName, field: &str, path: &str) -> Result<(), QueryError> {
    if owner.leads_index(field) {
        return Ok(());
    }
    Err(QueryError::InvalidExpand(ExpandError::UnindexedLink {
        path: path.to_string(),
        collection: name.clone(),
        field: field.to_string(),
    }))
}

/// The value of the relation field `field` of `row` as an id; `None` for a null.
fn link_value(row: &Row, field: &str) -> Option<RowId> {
    match row.get(field) {
        Some(Value::Text(id)) => Some(RowId::from(id.as_str())),
        _ => None,
    }
}

/// The id of a row, for its order: byte by byte, as SQLite's `COLLATE BINARY`.
fn row_id(row: &Row) -> Option<&str> {
    match row.get("id") {
        Some(Value::Text(id)) => Some(id.as_str()),
        _ => None,
    }
}

/// The bytes of rows as JSON, counted as they are read, against a limit.
struct AnswerBytes {
    used: usize,
    limit: usize,
}

impl AnswerBytes {
    /// Counts `row` and a comma; false when the count passes the limit.
    fn add(&mut self, row: &Row) -> bool {
        let budget = self.limit.saturating_sub(self.used);
        let Some(size) = json_bytes(row, budget) else { return false };
        self.used = self.used.saturating_add(size).saturating_add(1);
        true
    }
}

/// What the expansion of some rows reads with (spec section 10): the plan, the condition of each node (the
/// read rule of its collection, in id order; none for a node of a dependent collection, which is left
/// out), the forward fields of the root that limit the nodes (`only`), the bounds, and what a node above a bound gives.
struct Expander<'a> {
    plan: &'a ExpandPlan,
    conditions: Vec<Option<Condition<'a>>>,
    only: Option<&'a BTreeSet<String>>,
    limits: ExpandLimits,
    /// True for a read of server code (`expand_on`): a node above a bound is `QueryError::ExpandTooLarge` (owner change to
    /// ruling T8-a). False for a subscription, whose `expanded` is a prefetch: the node is left out (spec section 10.4).
    refuse_over: bool,
}

impl Expander<'_> {
    /// The nodes of the plan for the parent rows `rows` (the root's), read on `conn` in its transaction, in
    /// plan order (breadth-first). Each node reads from the rows of its parent node as they are in the
    /// answer:
    /// - a forward node on the field `f`: the rows of the target whose id is a value of `f` in the parent
    ///   rows (each value once, nulls left out), with the id statements of `query_ids`;
    /// - a back node on the child's field `f`: for each parent row, the children whose `f` is its id, at
    ///   most `back_relation_rows` of them (the first by id); a parent with more is in the node's `capped`.
    ///
    /// The left-out rule (spec section 10.4): a node is left out, with every node under it, when its
    /// collection is dependent, when it is not under a field of `only`, when it has more than `node_rows`
    /// rows, or when its rows would make the rows of all nodes pass `bytes`. A node that is left out has
    /// no entry. `rows` do not count toward `bytes`. With `refuse_over`, a node above `node_rows` or `bytes` is
    /// `QueryError::ExpandTooLarge` in place of a node that is left out, and so is a back node with a capped parent.
    fn read(&self, conn: &Connection, authority: &Authority, rows: &[Row]) -> Result<Vec<NodeRows>, QueryError> {
        let mut read: Vec<Option<NodeRows>> = Vec::with_capacity(self.plan.nodes.len());
        let mut used = 0_usize;
        for (index, (node, condition)) in self.plan.nodes.iter().zip(&self.conditions).enumerate() {
            let parent_rows = match node.parent {
                None if self.only.is_some_and(|only| !matches!(&node.link, Link::Forward { field } if only.contains(field))) => None,
                None => Some(rows),
                Some(parent) => read.get(parent).and_then(Option::as_ref).map(|parent| parent.rows.as_slice()),
            };
            let (Some(parent_rows), Some(condition)) = (parent_rows, condition) else {
                read.push(None);
                continue;
            };
            let budget = self.limits.bytes.saturating_sub(used);
            match self.read_node(conn, authority, index, condition, parent_rows, budget)? {
                Some((rows, bytes)) => {
                    used = used.saturating_add(bytes);
                    read.push(Some(rows));
                }
                None => read.push(None),
            }
        }
        Ok(read.into_iter().flatten().collect())
    }

    /// The rows of the node `index` and their bytes. A node with more than `node_rows` rows or more than `budget` bytes is
    /// `QueryError::ExpandTooLarge` with `refuse_over`, else `None` (left out). The read stops at the first row that passes
    /// a bound. With `refuse_over`, a back node with a capped parent is `ExpandTooLarge` with `ExpandBound::Children`.
    fn read_node(
        &self,
        conn: &Connection,
        authority: &Authority,
        index: usize,
        condition: &Condition<'_>,
        parent_rows: &[Row],
        budget: usize,
    ) -> Result<Option<(NodeRows, usize)>, QueryError> {
        let node = &self.plan.nodes[index];
        let (mut count, mut bytes) = (0_usize, AnswerBytes { used: 0, limit: budget });
        let over = |bound: ExpandBound| QueryError::ExpandTooLarge { path: node.path.clone(), bound };
        let keep = |row: &Row| {
            count += 1;
            if count > self.limits.node_rows {
                return Err(over(ExpandBound::Rows(self.limits.node_rows)));
            }
            if !bytes.add(row) {
                // The bound of all nodes, not the part of it that this node had left: the caller set that one.
                return Err(over(ExpandBound::Bytes(self.limits.bytes)));
            }
            Ok(())
        };
        let result = match &node.link {
            Link::Forward { field } => {
                let keys: BTreeSet<RowId> = parent_rows.iter().filter_map(|row| link_value(row, field)).collect();
                let keys: Vec<&RowId> = keys.iter().collect();
                rows_by_ids(conn, &node.collection, condition, authority, &keys, keep).map(|rows| (rows, Vec::new()))
            }
            Link::Back { field } => {
                let parents: BTreeSet<RowId> = parent_rows.iter().filter_map(|row| link_value(row, "id")).collect();
                let parents: Vec<&RowId> = parents.iter().collect();
                read_children(conn, &node.collection, condition, authority, (field, self.limits.back_relation_rows), &parents, keep)
            }
        };
        match result {
            // Only `keep` gives this error, so it is a bound of this node and never a failure of the read.
            Err(QueryError::ExpandTooLarge { .. }) if !self.refuse_over => {
                tracing::debug!(path = %node.path, collection = %node.collection, rows = count, "a node of an expansion is left out");
                Ok(None)
            }
            Err(error) => Err(error),
            // A read of server code gives each list in full or not at all (owner ruling, round 2 of Task 8).
            Ok((_, capped)) if self.refuse_over && !capped.is_empty() => Err(over(ExpandBound::Children(self.limits.back_relation_rows))),
            Ok((rows, capped)) => Ok(Some((NodeRows { node: index, rows, capped }, bytes.used))),
        }
    }
}

/// The definition of `collection` in `schema`, or `UnknownCollection`.
fn definition_in<'a>(schema: &'a Schema, collection: &CollectionName) -> Result<&'a Collection, QueryError> {
    schema.collections.get(collection).ok_or_else(|| QueryError::UnknownCollection(collection.clone()))
}

/// Checks that each node of `plan` fits `schema` with `root` as its root: its collection exists,
/// its parent comes before it, and its link is a relation field with no read rule, of the parent's
/// collection to the node's (forward) or of the node's collection to the parent's (back), and a back
/// field is the first column of an index. So the SQL of a node names only fields of the schema, no
/// link value that a field rule hides drives a node, and no node scans a table. Only
/// `Schema::expand_plan` makes a plan, so a plan of another root is the one refusal that a caller can
/// cause; a parent at or after its node is a fault of the server (`QueryError::Internal`).
fn check_plan_in(schema: &Schema, root: &CollectionName, plan: &ExpandPlan) -> Result<(), QueryError> {
    for (index, node) in plan.nodes.iter().enumerate() {
        let parent = match node.parent {
            None => root,
            Some(parent) if parent < index => &plan.nodes[parent].collection,
            Some(_) => {
                return Err(QueryError::Internal(format!("the node \"{}\" of an expand plan comes before its parent", node.path)));
            }
        };
        let target = definition_in(schema, &node.collection)?;
        match &node.link {
            Link::Forward { field } => check_link_field(definition_in(schema, parent)?, field, Some(&node.collection), &node.path)?,
            Link::Back { field } => {
                check_link_field(target, field, Some(parent), &node.path)?;
                check_back_index(target, &node.collection, field, &node.path)?;
            }
        }
    }
    Ok(())
}

/// The checked plan and the condition of each node for `authority`, for `Expander::read`. With a user, a node of a
/// dependent collection gets no condition: it is left out. With full authority no rule applies, so no node is.
/// `node_fields` holds the field list of each node, by index in the plan (`None`: every field); empty, every node reads
/// every field. A node with a list also reads the link columns of `ReadColumns::of_node`.
fn expander_in<'a>(
    schema: &'a Schema,
    authority: &Authority,
    root: &CollectionName,
    plan: &'a ExpandPlan,
    only: Option<&'a BTreeSet<String>>,
    limits: ExpandLimits,
    node_fields: &[Option<FieldList>],
) -> Result<Expander<'a>, QueryError> {
    check_plan_in(schema, root, plan)?;
    if !node_fields.is_empty() && node_fields.len() != plan.nodes.len() {
        return Err(QueryError::Internal(format!("an expansion has {} field lists for {} nodes", node_fields.len(), plan.nodes.len())));
    }
    // The nodes have no filter and the id order: the condition is the read rule over the table.
    let conditions = plan
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| {
            if matches!(authority, Authority::User(_)) && schema.is_dependent(&node.collection) {
                return Ok(None);
            }
            let definition = definition_in(schema, &node.collection)?;
            let condition = condition_in(schema, definition, authority, &node.collection, None, CheckedOrder::ID)?;
            Ok(Some(match node_fields.get(index).and_then(Option::as_ref) {
                Some(list) => condition.with_columns(ReadColumns::of_node(definition, list, authority, plan, index)),
                None => condition,
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Expander { plan, conditions, only, limits, refuse_over: false })
}

/// The nodes of `plan` for `rows` of `root` as `authority` reads them, on `conn` (a reader's transaction, or the open
/// transaction of the writer): `Database::expand_rows` for a connection and a schema. Each node's rows pass the read rule
/// of the node's own collection and are projected with its field rules, so a row that the user cannot read is in no node
/// and gives no link to a deeper one. `node_fields` is the field list of each node (see `expander_in`); the rows of a
/// node with a list still hold its link columns, which the caller strips. It is the expansion of a read of server code: a
/// node above a bound of `limits`, and a back node with a parent that has more children than the cap, is
/// `QueryError::ExpandTooLarge`, never left out or capped (owner change to ruling T8-a, round 2 of Task 8). So every
/// `NodeRows` that it gives has no capped parent.
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the expansion; a struct would only rename them")]
pub(crate) fn expand_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    root: &CollectionName,
    rows: &[Row],
    plan: &ExpandPlan,
    limits: ExpandLimits,
    node_fields: &[Option<FieldList>],
) -> Result<Vec<NodeRows>, QueryError> {
    let expander = Expander { refuse_over: true, ..expander_in(schema, authority, root, plan, None, limits, node_fields)? };
    let nodes = expander.read(conn, authority, rows)?;
    let (node_rows, capped) = node_counts(&nodes);
    tracing::debug!(collection = %root, rows = rows.len(), nodes = nodes.len(), left_out = plan.nodes.len() - nodes.len(), node_rows, capped, "expanded rows");
    Ok(nodes)
}

/// The groups of an aggregate of `collection` for `authority`, on `conn`: `Database::query_aggregate` for a connection and a
/// schema. The read rule of the collection is in the one statement, so a row that the rule hides is never counted, summed,
/// or compared, and no group exists for it. Nothing in an error holds a value of a row.
pub(crate) fn aggregate_on(
    conn: &Connection,
    schema: &Schema,
    authority: &Authority,
    collection: &CollectionName,
    filter: Option<&Expr>,
    query: &AggregateQuery,
) -> Result<AggregateSnapshot, QueryError> {
    let definition = definition_in(schema, collection)?;
    let aggregate = definition.checked_aggregate(query, authority).map_err(QueryError::InvalidAggregate)?;
    if let Some(filter) = filter {
        definition.check_filter_for(filter, authority).map_err(QueryError::InvalidExpression)?;
    }
    let condition = condition_in(schema, definition, authority, collection, filter, CheckedOrder::ID)?;
    let text = aggregate.statement(&condition.source, &condition.sql);
    let mut params = condition.params.clone();
    params.push(Scalar::Int(i64::try_from(MAX_GROUPS + 1).map_err(storage)?));
    // The first read of the transaction fixes its snapshot; the groups come from the same one.
    let seq = read_seq(conn)?;
    let overflowed = |error: rusqlite::Error| match &error {
        rusqlite::Error::SqliteFailure(_, Some(message)) if message == "integer overflow" => match aggregate.int_sum_measure() {
            Some(measure) => QueryError::AggregateOverflow { measure },
            None => storage(error),
        },
        _ => storage(error),
    };
    let mut statement = conn.prepare(&text).map_err(storage)?;
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter())).map_err(overflowed)?;
    let (mut groups, mut overflow, mut bytes) = (Vec::new(), None, 0_usize);
    while let Some(raw) = rows.next().map_err(overflowed)? {
        let (group, overflowed) = aggregate.group(raw)?;
        overflow = overflow.or(overflowed);
        // The groups as the JSON array of a frame: each group and a comma, counted as they come, so that
        // reading stops at the cap.
        let budget = MAX_AGGREGATE_BYTES.saturating_sub(bytes);
        let Some(size) = group_bytes(&group, budget) else {
            return Err(QueryError::AggregateTooLarge { limit: MAX_AGGREGATE_BYTES });
        };
        bytes = bytes.saturating_add(size).saturating_add(1);
        groups.push(group);
    }
    let dependent = schema.is_dependent(collection);
    if groups.len() > MAX_GROUPS {
        tracing::debug!(collection = %collection, dependent, limit = MAX_GROUPS, "an aggregate has too many groups");
        return Err(QueryError::TooManyGroups { limit: MAX_GROUPS });
    }
    if let Some(measure) = overflow {
        tracing::debug!(collection = %collection, dependent, measure = %measure, "an aggregate overflows");
        return Err(QueryError::AggregateOverflow { measure });
    }
    tracing::debug!(
        collection = %collection,
        dependent,
        group_fields = query.group_by.len(),
        measures = query.measures.len(),
        groups = groups.len(),
        seq,
        "aggregate query"
    );
    Ok(AggregateSnapshot { groups, seq })
}

/// What the checks of an ordered query give (`Database::ordered_read`), for its read in a transaction
/// (`Database::read_window`).
struct OrderedRead<'a> {
    /// The schema of the read: the one that the caller took for it.
    schema: &'a Schema,
    definition: &'a Collection,
    filter: Option<&'a Expr>,
    order: CheckedOrder<'a>,
    extent: &'a Extent,
    /// The condition of the filter alone: the end value of a `Limit` is read from it.
    base: Condition<'a>,
}

/// The root of an expanded answer, checked: a plain query or an ordered one.
enum RootRead<'a> {
    Plain(Condition<'a>),
    Ordered(OrderedRead<'a>),
}

/// The statement of the changed rows of a delta and its bound values: the columns of the collection,
/// `_version`, and whether the row matches now (the condition, as the column `__visible`: 1, 0 or NULL), of each row
/// whose `_seq` is above `since`, in id order, at most `limit` rows. The condition is in the select list,
/// before the source, so its values come first: the condition's, the source's, `since`, `limit`.
///
/// The order term is `+r."id"`: the unary plus keeps SQLite from reading the primary key index for the
/// order, which would scan the whole table to avoid a sort. So it searches the `_seq` index for the
/// changed rows and sorts only them.
fn delta_statement(condition: &Condition<'_>, since: u64, limit: usize) -> Result<(String, Vec<Scalar>), QueryError> {
    let Condition { definition: collection, source, sql, params, source_params, .. } = condition;
    let columns: Vec<String> = collection.fields.keys().map(|f| format!("{ROW_ALIAS}.\"{f}\"")).collect();
    let (source_values, condition_values) = params.split_at((*source_params).min(params.len()));
    let mut values = condition_values.to_vec();
    values.extend_from_slice(source_values);
    values.push(Scalar::Int(i64::try_from(since).map_err(storage)?));
    values.push(sql_limit(limit));
    let text = format!(
        "SELECT {}, {ROW_ALIAS}.\"_version\", ({sql}) AS \"__visible\" FROM {source} WHERE {ROW_ALIAS}.\"_seq\" > ? ORDER BY +{ROW_ALIAS}.\"id\" COLLATE BINARY LIMIT ?",
        columns.join(", ")
    );
    Ok((text, values))
}

/// The changed rows of a delta (`delta_statement`): the rows that match, read whole, and the ids of the
/// rows that do not; no field of a row that does not match is read. A row matches only when `__visible` is
/// 1: 0 (false) and NULL (unknown) are "not visible", so the row goes in the deletes (spec 3.2).
fn changed_rows(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    since: u64,
    limit: usize,
) -> Result<(Vec<Row>, Vec<RowId>), QueryError> {
    let collection = condition.definition;
    let (text, params) = delta_statement(condition, since, limit)?;
    let mut statement = conn.prepare(&text).map_err(storage)?;
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter())).map_err(storage)?;
    let id_index = collection.fields.keys().position(|field| field == "id");
    let visible_index = collection.fields.len() + 1;
    let (mut matching, mut other) = (Vec::new(), Vec::new());
    while let Some(raw) = rows.next().map_err(storage)? {
        let visible: Option<i64> = raw.get(visible_index).map_err(storage)?;
        // NULL is unknown, which is "not visible", as 0 is.
        if visible.unwrap_or(0) == 0 {
            let index = id_index.ok_or_else(|| storage(format!("collection \"{name}\" has no id column")))?;
            let id: String = raw.get(index).map_err(storage)?;
            other.push(RowId::from(id.as_str()));
            continue;
        }
        let mut row = Row::new();
        for (index, (field, spec)) in collection.fields.iter().enumerate() {
            let value = Value::from_stored(&spec.field_type, raw.get_ref(index).map_err(storage)?)
                .map_err(|e| QueryError::Storage(format!("collection \"{name}\", field \"{field}\": {}", chain_text(&e))))?;
            row.insert(field.clone(), value);
        }
        let version: i64 = raw.get(collection.fields.len()).map_err(storage)?;
        row.insert("_version".into(), Value::Int(version));
        matching.push(row);
    }
    Ok((matching, other))
}

/// The collection's definition, when `column` is one of its fields (a scope column): `UnknownCollection` or
/// `InvalidExpression`. So the column is a name of the schema before it is a bound value or a part of a condition.
pub(crate) fn scope_definition<'a>(schema: &'a Schema, collection: &CollectionName, column: &str) -> Result<&'a Collection, QueryError> {
    let definition = definition_in(schema, collection)?;
    if !definition.fields.contains_key(column) {
        return Err(QueryError::InvalidExpression(ExprError::UnknownField(column.to_string())));
    }
    Ok(definition)
}

/// The condition of the live rows of one scope, from the compiler with full authority and the filter `{column: scope}`
/// (ruling 19). The scope is a bound value.
fn scope_condition<'a>(schema: &'a Schema, collection: &CollectionName, column: &str, scope: &RowId) -> Result<Condition<'a>, QueryError> {
    let definition = scope_definition(schema, collection, column)?;
    let filter = Expr::Eq(Box::new(Expr::Field(column.to_string())), Box::new(Expr::Value(Scalar::Text(scope.to_string()))));
    definition.check_filter_for(&filter, &Authority::Full).map_err(QueryError::InvalidExpression)?;
    condition_in(schema, definition, &Authority::Full, collection, Some(&filter), CheckedOrder::ID)
}

/// The statement of a scope read and its bound values: the id and `_seq` of each row of the condition whose `_seq` is above
/// `after`, ordered by `_seq` then id, at most `limit`. The order is on `_seq` so that SQLite reads the index of `_seq` in
/// order and stops at the limit. Only this text is new; the source, the rule and the filter are the compiler's.
///
/// `after` = `None` is a read from the start: it binds -1, so that a row with `_seq` 0 (raw SQL in a migration or in
/// `with_writer` writes no number) is also listed. The text is the same for both reads.
fn scope_statement(condition: &Condition<'_>, after: Option<u64>, limit: usize) -> Result<(String, Vec<Scalar>), QueryError> {
    let Condition { source, sql, params, .. } = condition;
    let mut values = params.clone();
    let after = match after {
        Some(after) => i64::try_from(after).map_err(storage)?,
        None => -1,
    };
    values.push(Scalar::Int(after));
    values.push(sql_limit(limit));
    let text = format!(
        "SELECT {ROW_ALIAS}.\"id\", {ROW_ALIAS}.\"_seq\" FROM {source} WHERE {sql} AND {ROW_ALIAS}.\"_seq\" > ? ORDER BY {ROW_ALIAS}.\"_seq\", {ROW_ALIAS}.\"id\" COLLATE BINARY LIMIT ?"
    );
    Ok((text, values))
}

/// Runs a scope statement and gives its rows and the steps of full table scan that it took.
fn scope_rows(conn: &Connection, text: &str, params: &[Scalar]) -> Result<(Vec<(RowId, u64)>, i32), QueryError> {
    let mut statement = conn.prepare(text).map_err(storage)?;
    let mut rows = Vec::new();
    {
        let mut result = statement.query(rusqlite::params_from_iter(params.iter())).map_err(storage)?;
        while let Some(raw) = result.next().map_err(storage)? {
            let id: String = raw.get(0).map_err(storage)?;
            let seq: i64 = raw.get(1).map_err(storage)?;
            let seq = u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}")))?;
            rows.push((RowId::from(id.as_str()), seq));
        }
    }
    Ok((rows, statement.get_status(rusqlite::StatementStatus::FullscanStep)))
}

/// One page of a scope read (`Database::scope_changes`).
#[derive(Clone, Copy)]
pub(crate) struct ScopePage {
    /// The rows above this number; `None` for all of them, also the rows with `_seq` 0.
    pub(crate) after: Option<u64>,
    /// The rows of the page before the rest of its last commit.
    pub(crate) limit: usize,
    /// When set, the page has at most `most` + 1 rows in all, also when the rest of the last commit has more: a caller
    /// that gets more than `most` rows knows that the page was cut.
    pub(crate) most: Option<usize>,
}

/// The live rows of one scope after `page.after`, with `newest`, on `conn` (a reader's transaction): `newest` is read
/// first, so that it fixes the snapshot of the rows (`Database::scope_changes`). The second value is the steps of full
/// table scan.
pub(crate) fn scope_changes_on(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    column: &str,
    scope: &RowId,
    page: ScopePage,
) -> Result<(ScopeChanges, i32), QueryError> {
    let ScopePage { after, limit, most } = page;
    let condition = scope_condition(schema, collection, column, scope)?;
    let (text, params) = scope_statement(&condition, after, limit)?;
    let newest = read_seq(conn)?;
    let (mut rows, scans) = scope_rows(conn, &text, &params)?;
    // A full page may end inside one commit: the rest of that commit's rows follow, so that `after` = the last number loses
    // none. The rest has a bound: the rows that raw SQL wrote all have `_seq` 0, so one number can hold each row of a scope.
    let rest = most.map_or(usize::MAX, |most| most.saturating_add(1).saturating_sub(rows.len()));
    if let Some((last_id, last_seq)) = rows.last().filter(|_| rows.len() >= limit && rest > 0).cloned() {
        let Condition { source, sql, params, .. } = &condition;
        let mut values = params.clone();
        values.push(Scalar::Int(i64::try_from(last_seq).map_err(storage)?));
        values.push(Scalar::Text(last_id.to_string()));
        values.push(sql_limit(rest));
        let text = format!(
            "SELECT {ROW_ALIAS}.\"id\", {ROW_ALIAS}.\"_seq\" FROM {source} WHERE {sql} AND {ROW_ALIAS}.\"_seq\" = ? AND {ROW_ALIAS}.\"id\" > ? ORDER BY {ROW_ALIAS}.\"id\" COLLATE BINARY LIMIT ?"
        );
        rows.extend(scope_rows(conn, &text, &values)?.0);
    }
    Ok((ScopeChanges { newest, rows }, scans))
}

/// The largest `_seq` of the live rows of one scope, or 0 with none.
pub(crate) fn newest_row_in_scope(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    column: &str,
    scope: &RowId,
) -> Result<u64, QueryError> {
    let condition = scope_condition(schema, collection, column, scope)?;
    let Condition { source, sql, params, .. } = &condition;
    let text = format!("SELECT max({ROW_ALIAS}.\"_seq\") FROM {source} WHERE {sql}");
    let newest: Option<i64> = conn.query_row(&text, rusqlite::params_from_iter(params.iter()), |r| r.get(0)).map_err(storage)?;
    newest.map_or(Ok(0), |seq| u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}"))))
}

/// The ids of the tombstones of `collection` (its address) after `since`, at most `limit` of them.
fn tombstones_after(conn: &Connection, collection: &CollectionName, since: u64, limit: usize) -> Result<Vec<RowId>, QueryError> {
    let mut statement = conn.prepare(TOMBSTONE_STATEMENT).map_err(storage)?;
    let since = i64::try_from(since).map_err(storage)?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let ids = statement
        .query_map(rusqlite::params![collection.to_string(), since, limit], |raw| raw.get::<_, String>(0))
        .map_err(storage)?
        .map(|id| id.map(|id| RowId::from(id.as_str())).map_err(storage))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

/// One change of a follow read: the collection, the id, the sequence number and the newest row (`None`: deleted).
type FollowEntry = (CollectionName, String, u64, Option<Row>);

/// The statement of the live rows of a follow window and its bound values (fact B3 of plan mail-1b): the columns of the
/// collection, `_version` and `_seq` of each row of the condition with `after < _seq <= through`, ordered by `_seq` then id,
/// at most `limit`. The condition is the compiler's, with full authority and no filter, so it has no scope; only this text is
/// new, as the one of `scope_statement`. The names come from the validated schema, and each value is bound.
fn follow_statement(condition: &Condition<'_>, after: u64, through: u64, limit: usize) -> Result<(String, Vec<Scalar>), QueryError> {
    let Condition { definition: collection, source, sql, params, .. } = condition;
    let columns: Vec<String> = collection.fields.keys().map(|f| format!("{ROW_ALIAS}.\"{f}\"")).collect();
    let mut values = params.clone();
    values.push(Scalar::Int(i64::try_from(after).map_err(storage)?));
    values.push(Scalar::Int(i64::try_from(through).map_err(storage)?));
    values.push(sql_limit(limit));
    let text = format!(
        "SELECT {}, {ROW_ALIAS}.\"_version\", {ROW_ALIAS}.\"_seq\" FROM {source} WHERE {sql} AND {ROW_ALIAS}.\"_seq\" > ? AND {ROW_ALIAS}.\"_seq\" <= ? ORDER BY {ROW_ALIAS}.\"_seq\", {ROW_ALIAS}.\"id\" COLLATE BINARY LIMIT ?",
        columns.join(", ")
    );
    Ok((text, values))
}

/// The columns of the table `?1` and their declared types in the snapshot of the read (fix rounds 1 and 2, M3; final
/// wave, R32): an operation can drop the table or change its columns or their types, and commit, before it installs its
/// schema. No row means no table. The limit that stays: a change that keeps the declared type (the values of an enum,
/// the shape of a json field, a relation to another target) is not seen here. A read of the old schema then takes
/// such a row as it is, and one batch can come late, until the next read after the install gives `CollectionsChanged`.
const FOLLOW_COLUMNS: &str = "SELECT name, type FROM pragma_table_info(?1)";

/// The type affinity of the declared column type `declared`, by the rules of SQLite (section 3.1 of its data types
/// page), so that `INT` and `INTEGER` are one type.
fn affinity(declared: &str) -> &'static str {
    let upper = declared.to_ascii_uppercase();
    if upper.contains("INT") {
        "INTEGER"
    } else if ["CHAR", "CLOB", "TEXT"].iter().any(|part| upper.contains(part)) {
        "TEXT"
    } else if upper.is_empty() || upper.contains("BLOB") {
        "BLOB"
    } else if ["REAL", "FLOA", "DOUB"].iter().any(|part| upper.contains(part)) {
        "REAL"
    } else {
        "NUMERIC"
    }
}

/// The end of a follow read on a reader's transaction.
enum FollowOutcome {
    /// The changes of the window.
    Read(FollowRead),
    /// `after` is below this horizon.
    Below(u64),
    /// A followed collection is not in the schema, or its table (or a column of a field, with the declared type of the
    /// field) is not in the snapshot.
    Changed,
}

/// The live rows and the tombstones of `collection` with `after < seq <= through`, at most `limit` of each, added to `out`.
/// `false` (and nothing read) when the schema has no `collection`, or the snapshot has no table of it or no column of one
/// of its fields with the declared type of that field.
fn follow_collection(
    conn: &Connection,
    schema: &Schema,
    collection: &CollectionName,
    (after, through, limit): (u64, u64, usize),
    out: &mut Vec<FollowEntry>,
) -> Result<bool, QueryError> {
    let definition = match definition_in(schema, collection) {
        Ok(definition) => definition,
        Err(QueryError::UnknownCollection(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut statement = conn.prepare(FOLLOW_COLUMNS).map_err(storage)?;
    let columns = statement
        .query_map([collection.table()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(storage)?
        .collect::<Result<std::collections::BTreeMap<String, String>, _>>()
        .map_err(storage)?;
    // No column: the snapshot has no table. A field with no column, or with a column of another type: the table is of
    // another schema.
    let expected = definition.fields.iter().map(|(field, spec)| (field.as_str(), spec.field_type.column_type()));
    let fits = expected
        .chain([("_version", "INTEGER"), ("_seq", "INTEGER")])
        .all(|(field, column_type)| columns.get(field).is_some_and(|declared| affinity(declared) == column_type));
    if !fits {
        return Ok(false);
    }
    let condition = condition_in(schema, definition, &Authority::Full, collection, None, CheckedOrder::ID)?;
    let (text, values) = follow_statement(&condition, after, through, limit)?;
    let mut statement = conn.prepare(&text).map_err(storage)?;
    let mut rows = statement.query(rusqlite::params_from_iter(values.iter())).map_err(storage)?;
    let width = definition.fields.len();
    while let Some(raw) = rows.next().map_err(storage)? {
        let mut row = Row::new();
        for (index, (field, spec)) in definition.fields.iter().enumerate() {
            let value = Value::from_stored(&spec.field_type, raw.get_ref(index).map_err(storage)?)
                .map_err(|e| QueryError::Storage(format!("collection \"{collection}\", field \"{field}\": {}", chain_text(&e))))?;
            row.insert(field.clone(), value);
        }
        let version: i64 = raw.get(width).map_err(storage)?;
        row.insert("_version".into(), Value::Int(version));
        let seq: i64 = raw.get(width + 1).map_err(storage)?;
        let seq = u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}")))?;
        let id = match row.get("id") {
            Some(Value::Text(id)) => id.clone(),
            _ => return Err(storage(format!("collection \"{collection}\" has a row with no text id"))),
        };
        out.push((collection.clone(), id, seq, Some(row)));
    }
    let mut statement = conn.prepare(FOLLOW_TOMBSTONES).map_err(storage)?;
    let bounds = (i64::try_from(after).map_err(storage)?, i64::try_from(through).map_err(storage)?);
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut tombstones = statement.query(rusqlite::params![collection.to_string(), bounds.0, bounds.1, limit]).map_err(storage)?;
    while let Some(raw) = tombstones.next().map_err(storage)? {
        let id: String = raw.get(0).map_err(storage)?;
        let seq: i64 = raw.get(1).map_err(storage)?;
        let seq = u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}")))?;
        out.push((collection.clone(), id, seq, None));
    }
    Ok(true)
}

/// The changes of `collections` after `after` (ruling 12 of plan mail-1b), on `conn` (a reader's transaction), or the horizon
/// when `after` is below it. The newest number is read first, so that it fixes the window. Each collection gives at most
/// `FOLLOW_LIMIT + 1` rows and as many tombstones, so the first `FOLLOW_LIMIT + 1` changes of the merge are the first ones of
/// the window. When the limit ends inside one commit, the read ends at the commit before it; when that commit is the first
/// one of the window, the read gives each change of that commit (one commit is bounded by its write batch). Last, each row is
/// kept one time (`one_each`).
fn follow_on(conn: &Connection, schema: &Schema, collections: &[CollectionName], after: u64) -> Result<FollowOutcome, QueryError> {
    let through = read_seq(conn)?;
    let horizon = read_meta(conn, "horizon").map_err(storage)?;
    if after < horizon {
        return Ok(FollowOutcome::Below(horizon));
    }
    let mut changes = Vec::new();
    for collection in collections {
        if !follow_collection(conn, schema, collection, (after, through, FOLLOW_LIMIT + 1), &mut changes)? {
            return Ok(FollowOutcome::Changed);
        }
    }
    sort_follow(&mut changes);
    let Some(cut) = changes.get(FOLLOW_LIMIT).map(|(_, _, seq, _)| *seq) else {
        return Ok(FollowOutcome::Read(FollowRead { through, changes: one_each(changes) }));
    };
    if changes.first().is_some_and(|(_, _, seq, _)| *seq == cut) {
        let mut whole = Vec::new();
        for collection in collections {
            if !follow_collection(conn, schema, collection, (cut.saturating_sub(1), cut, usize::MAX), &mut whole)? {
                return Ok(FollowOutcome::Changed);
            }
        }
        return Ok(FollowOutcome::Read(FollowRead { through: cut, changes: one_each(whole) }));
    }
    changes.retain(|(_, _, seq, _)| *seq < cut);
    Ok(FollowOutcome::Read(FollowRead { through: cut.saturating_sub(1), changes: one_each(changes) }))
}

/// Sorts the changes of a follow by (sequence number, collection, id).
fn sort_follow(changes: &mut [FollowEntry]) {
    changes.sort_by(|a, b| (a.2, &a.0, &a.1).cmp(&(b.2, &b.0, &b.1)));
}

/// Keeps one change of each row (ruling R29): the one with the highest number. At an equal number the live row is kept: a
/// row that is live at the end of the window was inserted again after its delete in that commit (the stamp keeps the
/// delete's tombstone). Then sorts again. The step only removes changes, each of which a later change of the same row
/// replaces, so the cut and the limit still hold.
fn one_each(mut changes: Vec<FollowEntry>) -> Vec<FollowEntry> {
    changes.sort_by(|a, b| (&a.0, &a.1, std::cmp::Reverse(a.2), a.3.is_none()).cmp(&(&b.0, &b.1, std::cmp::Reverse(b.2), b.3.is_none())));
    changes.dedup_by(|later, kept| later.0 == kept.0 && later.1 == kept.1);
    sort_follow(&mut changes);
    changes
}

/// The end value of a window of `limit` rows: the first-term value of the `limit`-th row in the total
/// order of `condition` (its masked value for a field with a read rule), or an open window when fewer
/// rows match. One row is read, at `OFFSET limit - 1`.
///
/// The statement orders by the first term alone. The other terms and the id only order the rows of
/// one first-term value, so the `limit`-th first-term value is the same as in the total order. With an
/// index on the field, SQLite then walks the index and stops after `limit` rows; the total order
/// would sort the whole table.
fn end_value(conn: &Connection, condition: &Condition<'_>, order: CheckedOrder<'_>, limit: usize) -> Result<WindowEnd, QueryError> {
    let first = order.first().ok_or(QueryError::InvalidOrder(OrderError::NoTerms))?;
    let field = condition
        .definition
        .fields
        .get(&first.field)
        .ok_or_else(|| QueryError::InvalidOrder(OrderError::UnknownField { field: first.field.clone() }))?;
    let (text, params) = end_value_statement(condition, order, limit)?;
    let mut statement = conn.prepare(&text).map_err(storage)?;
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter())).map_err(storage)?;
    let Some(raw) = rows.next().map_err(storage)? else {
        return Ok(WindowEnd::Open);
    };
    let value = Value::from_stored(&field.field_type, raw.get_ref(0).map_err(storage)?)
        .map_err(|e| QueryError::Storage(format!("field \"{}\": {}", first.field, chain_text(&e))))?;
    let value = Scalar::try_from(&value).map_err(|e| QueryError::Storage(format!("field \"{}\": {e}", first.field)))?;
    Ok(WindowEnd::Until(value))
}

/// The statement of `end_value` and its bound values: the first term's column (masked for a field with a
/// read rule) of the row at `OFFSET limit - 1` (a bound value), ordered by the first term alone. An order
/// with no term gives an empty column list, which `end_value` never runs.
fn end_value_statement(condition: &Condition<'_>, order: CheckedOrder<'_>, limit: usize) -> Result<(String, Vec<Scalar>), QueryError> {
    let Condition { definition, source, sql, params, masked, .. } = condition;
    let first = order.first_term();
    let column = first.first().map_or_else(String::new, |term| definition.order_column(&term.field, *masked));
    let order_by = definition.order_terms(first, *masked).join(", ");
    let offset = i64::try_from(limit.saturating_sub(1)).map_err(storage)?;
    let mut params = params.clone();
    params.push(Scalar::Int(offset));
    Ok((format!("SELECT {column} FROM {source} WHERE {sql} ORDER BY {order_by} LIMIT 1 OFFSET ?"), params))
}

/// The rows as `authority` may see them (`Collection::project` for a user). Full authority and a collection
/// that hides no field (`Collection::hides_fields`) give the rows as they are, with no copy.
pub(crate) fn projected(collection: &Collection, authority: &Authority, rows: Vec<Row>) -> Vec<Row> {
    match authority {
        Authority::User(user) if collection.hides_fields() => rows.iter().map(|row| collection.project(row, user)).collect(),
        Authority::User(_) | Authority::Full => rows,
    }
}

/// The rows of `condition` projected for `authority`, in its order: at most `limit` (`RowLimits::snapshot_rows`), else
/// `QueryError::TooManyRows`. One row more than the limit is read, to tell a full result from one that is too large.
fn limited_rows(
    conn: &Connection,
    name: &CollectionName,
    condition: &Condition<'_>,
    authority: &Authority,
    limit: usize,
) -> Result<Vec<Row>, QueryError> {
    let rows = select_rows(conn, name, condition, Some(limit.saturating_add(1)))?;
    if rows.len() > limit {
        return Err(QueryError::TooManyRows { limit });
    }
    Ok(projected(condition.definition, authority, rows))
}

/// Logs a key read: the collection, the field, the count of values and of rows, never a value.
fn log_keys(key: &KeyField, values: &[RowId], answer: Result<(usize, u64), &QueryError>) {
    let (collection, field) = (key.collection(), key.field());
    match answer {
        Ok((rows, seq)) => tracing::debug!(collection = %collection, field, values = values.len(), rows, seq, "key query"),
        Err(error) => {
            tracing::debug!(collection = %collection, field, values = values.len(), code = error.code(), "a key query is refused");
        }
    }
}

/// The rows and the capped parents of some nodes, for logs.
fn node_counts(nodes: &[NodeRows]) -> (usize, usize) {
    nodes.iter().fold((0, 0), |(rows, capped), node| (rows + node.rows.len(), capped + node.capped.len()))
}

fn read_seq(conn: &Connection) -> Result<u64, QueryError> {
    let seq: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).map_err(storage)?;
    u64::try_from(seq).map_err(|e| storage(format!("the sequence number {seq} is out of range: {e}")))
}

/// 8 random bytes from the OS, as the bits of an `i64`, as `_meta.value` is an INTEGER. The one place that
/// makes a database id: the first open and [`replace_database_id`] both call it.
fn random_database_id() -> Result<i64, getrandom::Error> {
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random)?;
    Ok(i64::from_le_bytes(random))
}

/// Why [`replace_database_id`] failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DatabaseIdError {
    /// `_meta` or its `database_id` row cannot be read or written: this is not a Ferrobase database
    /// that a server has opened.
    #[error("cannot read or write the database id")]
    Storage(#[source] rusqlite::Error),
    /// The OS gave no random bytes.
    #[error("cannot make a database id")]
    Random(#[source] getrandom::Error),
}

/// Why a read or a write of the backup owner id failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BackupOwnerError {
    /// `_meta` cannot be read or written.
    #[error("cannot read or write the backup owner id")]
    Storage(#[source] rusqlite::Error),
    /// The OS gave no random bytes.
    #[error("cannot make a backup owner id")]
    Random(#[source] getrandom::Error),
    /// The row of `_meta` is not 16 bytes.
    #[error("the backup owner id of the database is not valid")]
    Malformed,
}

/// Gives the database a new random id and returns the old id and the new one. The id is part of every
/// session fingerprint (`ready.session`), so after this no client resumes: each gets snapshots.
///
/// It is for a data directory that was restored by hand from an older backup: its sequence numbers go
/// back, and a client could then get a delta that misses changes. The caller must hold the database
/// exclusively (no server on the data directory). The new id differs from the old one.
///
/// # Errors
///
/// A database with no `_meta` table or no `database_id` row, a failed write, or no random bytes.
pub fn replace_database_id(conn: &mut Connection) -> Result<(u64, u64), DatabaseIdError> {
    let tx = conn.transaction().map_err(DatabaseIdError::Storage)?;
    let ids = replace_id_in(&tx)?;
    tx.commit().map_err(DatabaseIdError::Storage)?;
    Ok(ids)
}

/// The body of [`replace_database_id`], inside the caller's open transaction: the old id and the new one. The migration
/// runner calls it in the transaction of a migration with a data step, so the id and the migration commit together.
///
/// # Errors
///
/// As [`replace_database_id`].
pub fn replace_database_id_in(tx: &Connection) -> Result<(u64, u64), DatabaseIdError> {
    replace_id_in(tx)
}

fn replace_id_in(tx: &Connection) -> Result<(u64, u64), DatabaseIdError> {
    let old: i64 = tx.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |r| r.get(0)).map_err(DatabaseIdError::Storage)?;
    let new = loop {
        let candidate = random_database_id().map_err(DatabaseIdError::Random)?;
        if candidate != old {
            break candidate;
        }
    };
    tx.execute("UPDATE _meta SET value = ?1 WHERE key = 'database_id'", [new]).map_err(DatabaseIdError::Storage)?;
    Ok((u64::from_le_bytes(old.to_le_bytes()), u64::from_le_bytes(new.to_le_bytes())))
}

/// The length of a backup owner id in bytes: shown as 32 lower-case hex characters.
const BACKUP_OWNER_BYTES: usize = 16;

/// The backup owner id of the database (32 lower-case hex characters), or `None` when no backup made one yet.
///
/// The backup owner id names the deployment that owns a backup target (plan 1e-6, ruling 1 of the final review). It is
/// NOT the database id: a data step, an unclean stop and `ferrobase data new-id` replace the database id, and never
/// this id, so the targets of a deployment stay its own. Only a restore gives a database a new one
/// ([`replace_backup_owner_id`]). It is stored as a 16-byte BLOB in `_meta('backup_owner_id')`: a BLOB keeps its bytes
/// in the INTEGER column, where a text of hex digits could become a number.
///
/// # Errors
/// `Storage` when `_meta` cannot be read; `Malformed` when the row is not a 16-byte BLOB.
pub fn backup_owner_id_of(conn: &Connection) -> Result<Option<String>, BackupOwnerError> {
    let stored: Option<rusqlite::types::Value> = conn
        .query_row("SELECT value FROM _meta WHERE key = 'backup_owner_id'", [], |r| r.get(0))
        .optional()
        .map_err(BackupOwnerError::Storage)?;
    match stored {
        None => Ok(None),
        Some(rusqlite::types::Value::Blob(bytes)) if bytes.len() == BACKUP_OWNER_BYTES => {
            Ok(Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect()))
        }
        Some(_) => Err(BackupOwnerError::Malformed),
    }
}

/// Writes 16 new random bytes as the backup owner id: `INSERT OR IGNORE` keeps an id that exists, `INSERT OR REPLACE`
/// replaces it.
fn write_backup_owner(conn: &Connection, replace: bool) -> Result<String, BackupOwnerError> {
    let mut random = [0_u8; BACKUP_OWNER_BYTES];
    getrandom::fill(&mut random).map_err(BackupOwnerError::Random)?;
    let written = if replace {
        conn.execute("INSERT OR REPLACE INTO _meta (key, value) VALUES ('backup_owner_id', ?1)", [&random[..]])
    } else {
        conn.execute("INSERT OR IGNORE INTO _meta (key, value) VALUES ('backup_owner_id', ?1)", [&random[..]])
    };
    written.map_err(BackupOwnerError::Storage)?;
    backup_owner_id_of(conn)?.ok_or(BackupOwnerError::Malformed)
}

/// The backup owner id of the database; made (16 random bytes) when there is none. The first backup calls it on the
/// writer of the server, or on the connection of the start under the lock of the data directory, so two calls never race.
/// A data step and `replace_database_id` never change it.
///
/// # Errors
/// As [`backup_owner_id_of`], a failed write, or no random bytes.
pub fn ensure_backup_owner_id(conn: &Connection) -> Result<String, BackupOwnerError> {
    match backup_owner_id_of(conn)? {
        Some(owner) => Ok(owner),
        None => write_backup_owner(conn, false),
    }
}

/// Gives the database a new backup owner id (16 random bytes) and returns it: for a restored database, which is a new
/// deployment and must not use the backup targets of the deployment that made the set. The caller holds the database
/// exclusively.
///
/// # Errors
/// A failed write, or no random bytes.
pub fn replace_backup_owner_id(conn: &Connection) -> Result<String, BackupOwnerError> {
    write_backup_owner(conn, true)
}

/// `Database::condition` for a schema, so that the writer can read with it on its open transaction (the reads
/// of a hook). It is the one place of the read rule of a read; see `Database::condition`.
pub(crate) fn condition_in<'a>(
    schema: &Schema,
    definition: &'a Collection,
    authority: &Authority,
    collection: &CollectionName,
    filter: Option<&Expr>,
    order: CheckedOrder<'_>,
) -> Result<Condition<'a>, QueryError> {
    let (rule_sql, rule_params) = match (authority, &definition.rules.read) {
        (Authority::Full, _) => ("(1)".to_string(), Vec::new()),
        (Authority::User(user), Some(rule)) => rule.to_sql(schema, collection, user),
        (Authority::User(_), None) => ("(0)".to_string(), Vec::new()),
    };
    // The filter sees a field that is hidden from the user as null; the read rule sees the real values.
    let query_sql = definition.query_sql(&collection.table(), filter, order, authority);
    let source_params = query_sql.source_params.len();
    let mut params = query_sql.source_params;
    params.extend(rule_params);
    params.extend(query_sql.condition_params);
    if params.len() > MAX_QUERY_PARAMS {
        tracing::debug!(collection = %collection, params = params.len(), limit = MAX_QUERY_PARAMS, "a filter is too large");
        return Err(QueryError::InvalidExpression(ExprError::FilterTooLarge { limit: MAX_QUERY_PARAMS }));
    }
    Ok(Condition {
        definition,
        source: query_sql.source,
        sql: format!("({rule_sql}) AND ({})", query_sql.condition),
        params,
        source_params,
        order_by: query_sql.order_by,
        masked: authority.user().is_some(),
        columns: ReadColumns::all(definition),
    })
}

/// The gate of every command that opens the database: a data directory (the parent of the `db` directory) with the marker
/// of a cut restore is refused before any file is made. The restore never opens the database here, so it needs no way past.
fn refuse_cut_restore(dir: &Path) -> Result<(), OpenError> {
    let is_db_dir = dir.file_name().is_some_and(|name| name == "db");
    let Some(data) = dir.parent().filter(|_| is_db_dir) else {
        return Ok(());
    };
    match crate::restore_marker::cut_restore(data) {
        Some(crate::restore_marker::CutRestore { set, replace, pre_migration, .. }) => {
            Err(OpenError::RestoreCut { set, replace, pre_migration })
        }
        None => Ok(()),
    }
}

pub(crate) fn read_database_id(conn: &Connection) -> Result<u64, QueryError> {
    let id: i64 = conn.query_row("SELECT value FROM _meta WHERE key = 'database_id'", [], |r| r.get(0)).map_err(storage)?;
    Ok(u64::from_le_bytes(id.to_le_bytes()))
}

impl Database {
    /// Opens (or creates) the database in `dir` and starts the writer thread. The schema must be valid;
    /// the tables are not checked here: the migration runner of `ferrobase-migrate` makes and checks
    /// them, through [`Database::with_writer`].
    ///
    /// # Errors
    ///
    /// An invalid schema, a directory or database file that cannot be opened, or a writer thread that cannot start.
    pub fn open(dir: &Path, mut schema: Schema, options: Options) -> Result<Database, OpenError> {
        schema.validate()?;
        #[cfg(any(test, feature = "test-support"))]
        let mut options = options;
        #[cfg(any(test, feature = "test-support"))]
        let (controlled, task_settings) = (
            options.checkpoint == crate::checkpoint::CheckpointMode::Controlled,
            crate::checkpoint::TaskSettings {
                on_checkpoint: options.on_checkpoint.take(),
                gate: options.checkpoint_gate.take(),
                busy_timeout_ms: options.checkpoint_busy_timeout_ms,
                on_busy: options.on_checkpoint_busy.take(),
            },
        );
        #[cfg(not(any(test, feature = "test-support")))]
        let (controlled, task_settings) = (true, crate::checkpoint::TaskSettings::default());
        // The writer's wait behind a `RESTART` (ruling 91) has the bound of the busy wait of the checkpoint connection.
        #[cfg(any(test, feature = "test-support"))]
        let restart_wait_ms =
            options.checkpoint_restart_wait_ms.or(options.checkpoint_busy_timeout_ms).unwrap_or(crate::checkpoint::CHECKPOINT_BUSY_MS);
        #[cfg(not(any(test, feature = "test-support")))]
        let restart_wait_ms = crate::checkpoint::CHECKPOINT_BUSY_MS;
        let restart_wait = Duration::from_millis(u64::from(restart_wait_ms));
        let (asker, asks) = crate::checkpoint::CheckpointTask::channel(restart_wait, wal_path(dir));
        let asker = controlled.then_some(asker);
        #[cfg(any(test, feature = "test-support"))]
        let yjs_fault = Arc::new(crate::yjs::FaultCount::default());
        #[cfg(any(test, feature = "test-support"))]
        let writer_yjs_fault = yjs_fault.clone();
        let (read_back_tx, read_back_rx) = mpsc::channel();
        options.row_limits.checked()?;
        // Only the data pointers: two pointers to one object can have two vtables.
        if options.seed.as_ref().is_some_and(|seed| Arc::as_ptr(&seed.clock()).cast::<()>() != Arc::as_ptr(&options.clock).cast::<()>()) {
            return Err(OpenError::SeedClockMismatch);
        }
        refuse_cut_restore(dir)?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let (writer, commands) = mpsc::channel();
        let data_dir = dir.to_path_buf();
        let schema = Arc::new(schema);
        let writer_schema = schema.clone();
        let served =
            Arc::new(Served { current: RwLock::new((schema, options.packages.clone())), stamp: std::sync::atomic::AtomicU64::new(0) });
        let writer_served = served.clone();
        let (durability, wal_ceiling, rows, reader_sizes) = (options.durability, options.wal_ceiling, options.row_limits, options.readers);
        let again = Arc::new(AtomicBool::new(false));
        let writer_again = again.clone();
        let (timer, limits, clock) = (options.hook_timer.clone(), options.hook_limits, options.clock.clone());
        let seed = options.seed.clone();
        let reads = ReadRegistry::default();
        let wal = WalCeiling { path: wal_path(dir), ceiling: wal_ceiling, next_round: 0, reads: reads.clone() };
        let life = Arc::new(WriterLife::default());
        let writer_life = life.clone();
        let wake = Arc::new(tokio::sync::watch::Sender::new(0_u64));
        let writer_wake = wake.clone();
        let after_wake = Arc::new(tokio::sync::watch::Sender::new(0_u64));
        let writer_after_wake = after_wake.clone();
        let commit_wake = Arc::new(tokio::sync::watch::Sender::new(0_u64));
        let writer_commit_wake = commit_wake.clone();
        let next_job = Arc::new(AtomicU64::new(1));
        let writer_next_job = next_job.clone();
        let owner_role = OwnerRole::default();
        let writer_owner_role = owner_role.clone();
        let read_only = crate::ReadOnly::default();
        let writer_read_only = read_only.clone();
        let stats = Arc::new(AtomicU64::new(0));
        let writer_stats = stats.clone();
        let write_guards = crate::WriteGuards::default();
        let writer_guards = write_guards.clone();
        let (drain_wake, drain_woken) = mpsc::channel();
        let writer_drain_wake = drain_wake.clone();
        let with_drain_runner = options.drain_runner;
        let seat_code: Arc<Mutex<Option<crate::seat::SeatCodeSource>>> = Arc::default();
        // The writer of this database runs in the span of its open: a line of a write goes to the org of the database.
        let writer_thread = ferrobase_spawn::thread("ferrobase-writer")
            .spawn(move || {
                let scope = ScopeFlag::default();
                let opened = open_writer_connection(&data_dir, &scope, &writer_owner_role).and_then(|mut conn| {
                    // The controlled checkpoint (ruling 30): no checkpoint of SQLite's own on the writer, and the WAL hook
                    // that writes the frame count of each commit. The value read back goes to the test-support reader.
                    let setup = |source| OpenError::Setup { path: db_path(&data_dir), source };
                    let read_back = if controlled {
                        crate::checkpoint::take_control(&conn).map_err(setup)?
                    } else {
                        crate::checkpoint::read_autocheckpoint(&conn).map_err(setup)?
                    };
                    let _ = read_back_tx.send(read_back);
                    if let Some((old_id, new_id)) = mark_open(&mut conn, durability)? {
                        tracing::warn!(
                            event = "unclean_stop",
                            old_id,
                            new_id,
                            "the last stop of the database was not clean; it has a new id, and each client takes new snapshots"
                        );
                    }
                    set_disk(&conn, durability, wal_ceiling)?;
                    let columns = load_columns(&conn, &writer_schema).map_err(OpenError::Columns)?;
                    // No command reached the writer yet, so the stored number is the one of the newest commit. The
                    // seed is set here, before the writer loop starts: the writer is the one sender of the watch.
                    let stored: i64 = conn
                        .query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0))
                        .map_err(|source| OpenError::Setup { path: data_dir.clone(), source })?;
                    let seq = u64::try_from(stored)
                        .map_err(|_| OpenError::Setup { path: data_dir.clone(), source: rusqlite::Error::IntegralValueOutOfRange(0, stored) })?;
                    // Before the first command: a write before the first `watch` of this start makes its departures.
                    let watched = WatchSet::load(&conn).map_err(|source| OpenError::Setup { path: db_path(&data_dir), source })?;
                    Ok((conn, columns, seq, watched))
                });
                match opened {
                    Ok((conn, columns, seq, watched)) => {
                        writer_commit_wake.send_replace(seq);
                        let _ = ready_tx.send(Ok(()));
                        let run = std::panic::catch_unwind(AssertUnwindSafe(|| {
                            let side = WriterSide {
                                wal,
                                scope,
                                again: writer_again,
                                served: writer_served,
                                commit_wake: writer_commit_wake,
                                watched,
                                next_job: writer_next_job,
                                read_only: writer_read_only,
                                checkpoint: asker,
                                #[cfg(any(test, feature = "test-support"))]
                                yjs_fault: writer_yjs_fault,
                                after_wake: writer_after_wake,
                                stats: writer_stats,
                                guards: writer_guards,
                                drain_wake: writer_drain_wake,
                            };
                            writer_loop(conn, writer_schema, columns, commands, options, &writer_wake, side)
                        }));
                        let end = match run {
                            Ok(end) => end,
                            Err(payload) => {
                                // The callers get `server_busy`: their reply channel closes.
                                tracing::error!(panic = %panic_message(payload), "the writer thread panicked; the database takes no more writes");
                                WriterEnd::Died
                            }
                        };
                        if end == WriterEnd::Died {
                            tracing::error!(event = "writer_died", "the writer thread died; the database takes no more writes");
                        }
                        writer_life.set(end);
                    }
                    Err(error) => {
                        writer_life.set(WriterEnd::Closed);
                        let _ = ready_tx.send(Err(error));
                    }
                }
            })
            .map_err(OpenError::Spawn)?;
        let writer_thread_id = writer_thread.thread().id();
        ready_rx.recv().map_err(|_| OpenError::WriterStopped)??;
        #[cfg(any(test, feature = "test-support"))]
        let autocheckpoint_read_back = read_back_rx.recv().map_err(|_| OpenError::WriterStopped)?;
        #[cfg(not(any(test, feature = "test-support")))]
        drop(read_back_rx);
        // After the writer made the file and its tables: the task has its own connection to it. With no task the receiver
        // is dropped, and the writer has no sender.
        let checkpoint =
            if controlled { Some(crate::checkpoint::CheckpointTask::start(&db_path(dir), asks, task_settings)?) } else { None };
        let readers = (0..reader_sizes.open).map(|_| open_reader(dir, 0)).collect::<Result<Vec<_>, _>>()?;
        if with_drain_runner {
            // The last step of the open that can fail: the runner holds a sender of the writer, and the writer ends
            // only when each sender is gone. An open that failed after this start would leave both threads and the
            // writer connection. The thread ends when the database and its writer are gone (`drain_runner`); no one
            // joins it.
            let (runner_writer, runner_code) = (writer.clone(), seat_code.clone());
            ferrobase_spawn::thread("ferrobase-drain")
                .spawn(move || drain_runner(&runner_writer, &runner_code, &drain_woken))
                .map_err(OpenError::Spawn)?;
        }
        Ok(Database {
            dir: dir.to_path_buf(),
            served,
            writer,
            writer_thread_id,
            writer_thread: Mutex::new(Some(writer_thread)),
            readers: Mutex::new(readers),
            reader_sizes,
            guard: OnceLock::new(),
            again,
            use_state: Mutex::default(),
            use_changed: std::sync::Condvar::new(),
            reads,
            timer,
            limits,
            rows,
            clock,
            seed,
            life,
            wake,
            after_wake,
            after_stamp: AtomicU64::new(0),
            commit_wake,
            next_job,
            owner_role,
            read_only,
            checkpoint: Mutex::new(checkpoint),
            #[cfg(any(test, feature = "test-support"))]
            autocheckpoint_read_back,
            #[cfg(any(test, feature = "test-support"))]
            yjs_fault,
            stats,
            #[cfg(any(test, feature = "test-support"))]
            readers_opened: AtomicU64::new(0),
            #[cfg(any(test, feature = "test-support"))]
            refuse_job_ends: AtomicBool::new(false),
            seat_code,
            drain_wake,
            write_guards,
            #[cfg(any(test, feature = "test-support"))]
            guard_hold: crate::write_guard::GuardHolds::default(),
            audit_reader: Mutex::new(None),
        })
    }

    /// The value of `PRAGMA wal_autocheckpoint` that the open read back on the writer connection before it put the WAL
    /// hook on (test-support): 0 with the controlled checkpoint.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn writer_autocheckpoint_read_back(&self) -> i32 {
        self.autocheckpoint_read_back
    }

    /// The count of `Options::yjs_append_fault` (test-support).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn yjs_fault_count(&self) -> &crate::yjs::FaultCount {
        &self.yjs_fault
    }

    /// Sends a write of the Yjs store to the writer and waits for its answer.
    pub(crate) fn yjs_command(&self, op: crate::yjs::YjsOp) -> Result<crate::yjs::YjsAnswer, crate::yjs::StoreError> {
        // A call from the writer thread would wait for itself.
        self.not_on_writer().map_err(|_| crate::yjs::StoreError::OnWriterThread)?;
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::Yjs { op: Box::new(op), span: crate::TraceContext::capture(), reply };
        self.writer.send(command).map_err(|_| crate::yjs::StoreError::Busy)?;
        answer.recv().map_err(|_| crate::yjs::StoreError::Busy)?
    }

    /// Attaches the code source of the seat check (`crate::seat`), or replaces the one before: `finish_backend` attaches
    /// the pool, and `serve` replaces it with the hub's server code. Each later write that has no session of its own
    /// and has an insert or update of `users` asks the source for a seat session (`ServerCode::seat_session`). The
    /// source must not hold the database strongly (the server code holds it): give it a `Weak`.
    ///
    /// The steps of a drain take their sessions from the same source ([`Database::drain_step`],
    /// `ServerCode::session`), and the drain runner runs no step before the first attach.
    pub fn attach_seat_code(&self, source: crate::seat::SeatCodeSource) {
        *self.seat_code.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
        // The drain runner waits for the first attach. With no runner, no one receives.
        let _ = self.drain_wake.send(());
    }

    /// The code source of the seat check, when one is attached.
    fn seat_source(&self) -> Option<crate::seat::SeatCodeSource> {
        self.seat_code.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Sets the owner role of the last-owner triggers of the auth crate (plan mail-1b, rulings R19 and R20): the role
    /// whose last enabled, accepted user no write may disable, give another role or delete. `None` turns the rule off.
    /// The writer's SQL function `ferrobase_owner_role()` reads it at each statement, so the change holds from the
    /// next write. The auth service sets it from `auth.firstRole` when it opens.
    pub fn set_owner_role(&self, role: Option<String>) {
        self.owner_role.set(role);
    }

    /// The read-only mode of this app (plan 9-1, ruling 14). A clone shares the mode.
    #[must_use]
    pub fn read_only(&self) -> crate::ReadOnly {
        self.read_only.clone()
    }

    /// The sizes of the pool of readers of this database (`Options::readers`).
    #[must_use]
    pub fn readers(&self) -> Readers {
        self.reader_sizes
    }

    /// The readers that the pool holds idle now.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn idle_readers_for_tests(&self) -> usize {
        self.readers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
    }

    /// Turns the read-only mode on, in two steps (`crate::read_only`). First no job run or scheduled fire starts, and the
    /// hooks of [`crate::ReadOnly::on_enter`] run, one after the other: their writes pass. Then the writer takes the
    /// command of the enter after the commands before it, so a batch that began before it commits; from then on the
    /// writer refuses each write with `read_only`. A second call when the mode is on runs the same steps.
    ///
    /// Returns the sequence number of the last commit, which includes the writes of the hooks: it does not move while the
    /// mode is on.
    ///
    /// # Errors
    ///
    /// [`WriterError::Stopped`] when the writer has stopped, and [`WriterError::Seq`] when the sequence number cannot be
    /// read (the mode is on then).
    pub async fn enter_read_only(&self) -> Result<u64, WriterError> {
        self.enter_read_only_within(Box::pin(std::future::pending()), crate::read_only::PastLimit::Fail).await
    }

    /// [`Database::enter_read_only`], with `limit` as the end of the time of the hooks (plan 9-1, Task 6). With
    /// [`PastLimit::Fail`](crate::read_only::PastLimit::Fail), an enter whose hooks do not end before `limit` fails; with
    /// [`PastLimit::TurnOn`](crate::read_only::PastLimit::TurnOn) (the close of an org), the hooks that still run are
    /// dropped, their flush is lost (a line at `warn`), and the mode turns on. An enter that fails before its command
    /// reaches the writer, or whose future is dropped before then, undoes its hold: the mode is then as it was before the
    /// enter (off, or on from an earlier enter). After the command reaches the writer, the writer turns the mode on also
    /// when the caller is gone.
    ///
    /// # Errors
    ///
    /// As [`Database::enter_read_only`]; [`WriterError::HooksLimit`] when the hooks did not end before `limit` with
    /// `PastLimit::Fail`.
    pub async fn enter_read_only_within(
        &self,
        limit: crate::read_only::BoxFuture<'static, ()>,
        past_limit: crate::read_only::PastLimit,
    ) -> Result<u64, WriterError> {
        self.not_on_writer()?;
        let undo = crate::read_only::UndoHold::hold(&self.read_only);
        {
            // The limit is dropped with this block: after the hooks, it is no wait of its clock any more.
            let hooks = self.read_only.run_hooks();
            tokio::pin!(hooks);
            tokio::select! {
                () = &mut hooks => {}
                () = limit => match past_limit {
                    crate::read_only::PastLimit::Fail => {
                        tracing::warn!(event = "read_only_hooks_limit", "the hooks of the read-only mode did not end in their limit; the enter fails");
                        return Err(WriterError::HooksLimit);
                    }
                    crate::read_only::PastLimit::TurnOn => {
                        tracing::warn!(
                            event = "read_only_hooks_limit",
                            "the hooks of the read-only mode did not end in their limit; their flush is lost and the mode turns on"
                        );
                    }
                },
            }
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.writer.send(WriterCommand::EnterReadOnly { reply }).map_err(|_| WriterError::Stopped)?;
        undo.keep();
        answer.await.map_err(|_| WriterError::Stopped)?
    }

    /// Turns the read-only mode off: the next write command runs again, and the job runner and the scheduler go on.
    pub fn leave_read_only(&self) {
        self.read_only.release();
        // A drain that waited for the end of the mode goes on. With no runner, no one receives.
        let _ = self.drain_wake.send(());
        tracing::info!("the app takes writes again");
    }

    /// Runs one step of the oldest drain now (`crate::drain`), and returns what it did; [`DrainStep::Idle`] when no
    /// delete waits. The step is one command of the writer, after the commands that wait. Its hooks (`beforeCommit`,
    /// and the `before` hooks of the delete) run in a session of the attached server code
    /// ([`Database::attach_seat_code`]); with none attached they do not run. The drain runner calls this
    /// (`Options::drain_runner`); a caller that runs the steps itself turns the runner off. Do not call it on the
    /// writer thread (from a hook): the call would wait for itself.
    ///
    /// # Errors
    ///
    /// `server_busy` when no runtime is free for the session, `read_only` in the read-only mode, and `storage`: the
    /// drain stays, and a later step can pass. A step that fails in another way is [`DrainStep::Failed`].
    pub fn drain_step(&self) -> Result<DrainStep, WriteError> {
        let source = self.seat_source();
        drain_step_on(&self.writer, |next| drain_session(source.as_ref(), next)).unwrap_or_else(|WriterGone| Err(drain_writer_gone()))
    }

    /// [`Database::drain_step`] with `session` for the hooks of the step, in place of a session of the attached server
    /// code.
    ///
    /// # Errors
    ///
    /// As [`Database::drain_step`].
    pub fn drain_step_with(&self, session: Option<Box<dyn HookSession>>) -> Result<DrainStep, WriteError> {
        drain_step_on(&self.writer, |_| Ok(session)).unwrap_or_else(|WriterGone| Err(drain_writer_gone()))
    }

    /// Holds the next write command on the writer thread, before it runs: the first receiver ends when the writer holds
    /// it, and the writer goes on when the test sends on (or drops) the sender. The commands after it wait in the queue.
    /// `kind` names the command: `write` (a batch), `transaction`, `sql`, `system`, `enqueue`, `jobs`, and so on
    /// (`WriterCommand::kind`). `write_begun` holds a batch later: after the writer took its claim (`WriteClaim`), before
    /// its check of the guarded rows and its ops.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn hold_next_write_for_tests(&self, kind: &'static str) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        self.read_only.arm_hold(kind)
    }

    /// The row limits of the reads of this database (`Options::row_limits`).
    #[must_use]
    pub fn row_limits(&self) -> RowLimits {
        self.rows
    }

    /// The seed source of a fresh seed run (`Options::seed`); the file service takes the ids of its files from it.
    #[must_use]
    pub fn seed(&self) -> Option<Arc<SeedSource>> {
        self.seed.clone()
    }

    /// The clock of the writer (`Options::clock`): the job runner reads the time and waits on it (spec 11.3).
    #[must_use]
    pub fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    /// Enqueues a job in its own small write transaction (spec 11.2): a row of `_jobs` only, with no sequence number
    /// and no `Commit`. The answer is the id of the job, or of the waiting job with the same name and key. `claim` is the
    /// claim of the request of a call (spec 8.9): the writer takes it before the insert and at the commit, so a job of a
    /// call that ended first is not stored. A row that the enqueue added wakes the runner (`job_wake`).
    ///
    /// # Errors
    ///
    /// `invalid_row` for a payload above [`crate::MAX_JOB_PAYLOAD`] bytes; `server_error` when the caller ended first;
    /// `server_busy` when the writer has stopped; `storage` for a failure of SQLite.
    pub fn enqueue_job(&self, origin: &Origin, job: crate::jobs::NewJob, claim: Option<Arc<WriteClaim>>) -> Result<String, DbError> {
        self.send_enqueue(origin, job, claim, false).map(|enqueued| enqueued.id)
    }

    /// As [`Database::enqueue_job`] for a job with a key, but it adds no row when a job of the package, the name and the
    /// key waits or runs. True when it added the job (spec 15.3: one job at a time for each document).
    ///
    /// # Errors
    ///
    /// As [`Database::enqueue_job`].
    pub fn enqueue_job_if_idle(&self, origin: &Origin, job: crate::jobs::NewJob) -> Result<bool, DbError> {
        self.send_enqueue(origin, job, None, true).map(|enqueued| enqueued.added)
    }

    fn send_enqueue(
        &self,
        origin: &Origin,
        job: crate::jobs::NewJob,
        claim: Option<Arc<WriteClaim>>,
        unless_running: bool,
    ) -> Result<crate::jobs::Enqueued, DbError> {
        let (reply, answer) = mpsc::channel();
        let span = crate::TraceContext::capture();
        let command = WriterCommand::Enqueue { origin: origin.clone(), job, claim, unless_running, span, reply };
        self.writer.send(command).map_err(|_| DbError::from(&writer_gone()))?;
        answer.recv().map_err(|_| DbError::from(&writer_gone()))?
    }

    /// One KV operation outside a transaction (ruling 20): a read on a reader connection; a write in its own small
    /// transaction on `_kv` and `_kv_limits` only, with no sequence number and no `Commit`, with the claim of its request. A
    /// row is live while its `expires_at` is after the clock of the database.
    ///
    /// # Errors
    ///
    /// `invalid_row` for a key, a value, a time to live, a limit, a prefix, an after, a max or a window out of its limit;
    /// `server_error` when the caller ended first; `server_busy` when the writer has stopped; `storage` for a failure of
    /// SQLite.
    pub fn kv(&self, op: crate::kv::KvOp, claim: Option<Arc<WriteClaim>>) -> Result<crate::kv::KvAnswer, DbError> {
        if !op.writes() {
            let now = self.clock.now_ms();
            let mut answer = None;
            self.with_reader(|conn| {
                answer = Some(crate::kv::apply_on(conn, &op, now));
                Ok(())
            })
            .map_err(|error| DbError::from(&error))?;
            return answer.unwrap_or_else(|| Err(DbError::from(&writer_gone())));
        }
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::Kv { op, claim, span: crate::TraceContext::capture(), reply };
        self.writer.send(command).map_err(|_| DbError::from(&writer_gone()))?;
        answer.recv().map_err(|_| DbError::from(&writer_gone()))?
    }

    /// Stores a one-time code (ruling 23): `mac` is the keyed hash of the code, never the code. Its own small write
    /// transaction on `_route_codes` only, with no sequence number and no `Commit`, with the claim of its request. `proof`
    /// is `None` or `Some("email")` (an email-proof code; the table refuses each other text).
    ///
    /// # Errors
    ///
    /// `server_error` when the caller ended first; `server_busy` when the writer has stopped; `storage` for a failure of
    /// SQLite (also an `id` that the package already has, or a `proof` that is not `email`).
    #[expect(clippy::too_many_arguments, reason = "each argument is one field of the stored code, and the claim of its request")]
    pub fn code_issue(
        &self,
        package: &str,
        id: &str,
        purpose: &str,
        subject: &str,
        mac: [u8; 32],
        expires_at: i64,
        proof: Option<&str>,
        claim: Option<Arc<WriteClaim>>,
    ) -> Result<(), DbError> {
        let op = crate::route_codes::CodeOp::Issue {
            package: package.to_string(),
            id: id.to_string(),
            purpose: purpose.to_string(),
            subject: subject.to_string(),
            mac: zeroize::Zeroizing::new(mac),
            expires_at,
            proof: proof.map(str::to_string),
        };
        self.code_command(op, claim).map(|_| ())
    }

    /// In one writer transaction: reads the row of `(package, id)`; when it is live (not used, not expired, fewer than
    /// [`crate::MAX_CODE_TRIES`] wrong tries) and its purpose is `purpose`, compares `mac` with the stored one in constant
    /// time; a match sets `used_at` and gives the subject; a mismatch raises `tries` and gives `Invalid`. Each other case
    /// gives `Invalid` and changes nothing. The writer serializes two redeems of one code, so one of them wins.
    ///
    /// # Errors
    ///
    /// As [`Database::code_issue`].
    pub fn code_redeem(
        &self,
        package: &str,
        id: &str,
        purpose: &str,
        mac: [u8; 32],
        claim: Option<Arc<WriteClaim>>,
    ) -> Result<crate::route_codes::Redeemed, DbError> {
        let op = crate::route_codes::CodeOp::Redeem {
            package: package.to_string(),
            id: id.to_string(),
            purpose: purpose.to_string(),
            mac: zeroize::Zeroizing::new(mac),
        };
        match self.code_command(op, claim)? {
            crate::route_codes::CodeAnswer::Redeemed(answer) => Ok(answer),
            crate::route_codes::CodeAnswer::Issued => Err(DbError::from(&writer_gone())),
        }
    }

    fn code_command(
        &self,
        op: crate::route_codes::CodeOp,
        claim: Option<Arc<WriteClaim>>,
    ) -> Result<crate::route_codes::CodeAnswer, DbError> {
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::Code { op, claim, span: crate::TraceContext::capture(), reply };
        self.writer.send(command).map_err(|_| DbError::from(&writer_gone()))?;
        answer.recv().map_err(|_| DbError::from(&writer_gone()))?
    }

    /// The schedules of `package`, by name (ruling 22), read on a reader connection.
    ///
    /// # Errors
    ///
    /// `storage` for a failure of SQLite; `server_busy` when the writer has stopped.
    pub fn cron_rows(&self, package: &str) -> Result<Vec<crate::cron::CronRow>, DbError> {
        let mut answer = None;
        self.with_reader(|conn| {
            answer = Some(crate::cron::rows_on(conn, package));
            Ok(())
        })
        .map_err(|error| DbError::from(&error))?;
        answer.unwrap_or_else(|| Err(DbError::from(&writer_gone())))
    }

    /// Makes the rows of `package` hold exactly `schedules` (by name): a new name gets `next_at` from `first`; a name
    /// whose spec, job or payload changed gets a new `next_at` from `first`; a name that `schedules` does not have is
    /// deleted. The rows of another package do not change. Each element is a row and its `first`; the `next_at` of the
    /// row itself is not read. The answer is the rows of the package after the change.
    ///
    /// # Errors
    ///
    /// `server_busy` when the writer has stopped; `storage` for a failure of SQLite.
    pub fn cron_sync(&self, package: &str, schedules: Vec<(crate::cron::CronRow, i64)>) -> Result<Vec<crate::cron::CronRow>, DbError> {
        let op = crate::cron::CronOp::Sync { package: package.to_string(), schedules };
        match self.cron_command(op)? {
            crate::cron::CronAnswer::Rows(rows) => Ok(rows),
            other => Err(DbError::from(&write_storage(format!("a schedule sync got the answer {other:?}")))),
        }
    }

    /// In one transaction: enqueues the job of `name` with the key `cron:<name>:<due>` and sets `next_at` to `next`,
    /// only when the row still has `next_at == due` (a swap between can have changed it). Gives true when it enqueued.
    /// A job that it added wakes the runner (`job_wake`).
    ///
    /// # Errors
    ///
    /// `server_busy` when the writer has stopped; `storage` for a failure of SQLite.
    pub fn cron_fire(&self, package: &str, name: &str, due: i64, next: i64, origin: &Origin) -> Result<bool, DbError> {
        let (package, name, origin) = (package.to_string(), name.to_string(), Box::new(origin.clone()));
        let op = crate::cron::CronOp::Fire { package, name, due, next, origin };
        match self.cron_command(op)? {
            crate::cron::CronAnswer::Fired(fired) => Ok(fired),
            other => Err(DbError::from(&write_storage(format!("a schedule fire got the answer {other:?}")))),
        }
    }

    /// Enqueues one run of the schedule `name` outside its plan, with the key `cron:<name>:<at>`; its `next_at` stays.
    /// Gives `None` when the table has no such schedule, `Some(false)` when a waiting job already has the key, so no
    /// job was added.
    ///
    /// # Errors
    ///
    /// As [`Database::cron_fire`].
    pub fn cron_run(&self, package: &str, name: &str, at: i64, origin: &Origin) -> Result<Option<bool>, DbError> {
        let (package, name, origin) = (package.to_string(), name.to_string(), Box::new(origin.clone()));
        let op = crate::cron::CronOp::Run { package, name, at, origin };
        match self.cron_command(op)? {
            crate::cron::CronAnswer::Ran(added) => Ok(added),
            other => Err(DbError::from(&write_storage(format!("a schedule run got the answer {other:?}")))),
        }
    }

    /// One operation on the private tables of files (`_files`, `_file_refs`, `_file_trash`, `_file_thumbs`, `_file_store`). A write op is its own small
    /// write transaction with no sequence number and no `Commit`; a read op runs on a reader.
    ///
    /// # Errors
    ///
    /// `not_found` when `DeleteUnattached` has no row; `conflict` when the file is attached; `invalid_row` for a hash
    /// that is not 64 lower-case hex characters, or a size above `i64::MAX`; `storage` for a failure of SQLite;
    /// `server_busy` when the writer has stopped.
    pub fn files(&self, op: crate::files::FilesOp) -> Result<crate::files::FilesAnswer, DbError> {
        if !op.writes() {
            let now = self.clock.now_ms();
            let mut answer = None;
            self.with_reader(|conn| {
                answer = Some(crate::files::apply_on(conn, &op, now));
                Ok(())
            })
            .map_err(|error| DbError::from(&error))?;
            return answer.unwrap_or_else(|| Err(DbError::from(&writer_gone())));
        }
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::Files { op, span: crate::TraceContext::capture(), reply };
        self.writer.send(command).map_err(|_| DbError::from(&writer_gone()))?;
        answer.recv().map_err(|_| DbError::from(&writer_gone()))?
    }

    /// The rows of `_packages`, by name.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn package_rows(&self) -> Result<Vec<crate::PackageRow>, QueryError> {
        self.with_reader(|conn| crate::packages::rows_on(conn).map_err(storage))
    }

    /// The rows of `_package_lock`, by name and version.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn lock_rows(&self) -> Result<Vec<crate::LockRow>, QueryError> {
        self.with_reader(|conn| crate::package_lock::lock_rows_on(conn).map_err(storage))
    }

    /// Writes the base set `rows` (each with `installed_at` and `updated_at` ignored: the writer's time is used) in one
    /// small write transaction: a new name is inserted; a row whose `version`, `manifest`, `schema`, `source` or `grants`
    /// differs is updated with `updated_at` (`kind` and `origin` stay); an equal row is not written. A stored row whose
    /// name is not in `rows` is left (the caller refused the start before, ruling 19). Gives the names that it inserted
    /// or updated.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn record_packages(&self, rows: Vec<crate::PackageRow>) -> Result<Vec<String>, WriteError> {
        let now_ms = self.clock.now_ms();
        let (_, changed) = self.system_write(Vec::new(), move |tx| crate::packages::record_on(tx, &rows, now_ms).map_err(write_storage))?;
        Ok(changed)
    }

    /// Writes `grants` to the row `name` in one small system write; false when the row does not exist.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn set_grants(&self, name: &str, grants: &crate::grants::Grants) -> Result<bool, WriteError> {
        let (name, json, now_ms) = (name.to_string(), grants.to_json(), self.clock.now_ms());
        let (_, found) =
            self.system_write(Vec::new(), move |tx| crate::packages::set_grants_on(tx, &name, &json, now_ms).map_err(write_storage))?;
        Ok(found)
    }

    /// Sets each `running` run of `env` to `failed` (`interrupted`), then starts the run `max(run) + 1` of `env`
    /// (ruling 57; the one-run lock of the caller makes this safe). Gives the number of the new run.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn begin_seed_run(&self, env: &str) -> Result<i64, WriteError> {
        let (env, now_ms) = (env.to_string(), self.clock.now_ms());
        let (_, run) = self.system_write(Vec::new(), move |tx| crate::seeded::begin_run_on(tx, &env, now_ms).map_err(write_storage))?;
        Ok(run)
    }

    /// Ends the run with `done` (`error` is `None`) or `failed` and the error text.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn end_seed_run(&self, env: &str, run: i64, error: Option<&str>) -> Result<(), WriteError> {
        let (env, error, now_ms) = (env.to_string(), error.map(str::to_string), self.clock.now_ms());
        self.system_write(Vec::new(), move |tx| crate::seeded::end_run_on(tx, &env, run, error.as_deref(), now_ms).map_err(write_storage))?;
        Ok(())
    }

    /// The rows of (`package`, `env`) whose `run` is below `run` (the rows that the run no longer seeds), in id order.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn stale_seeded(&self, package: &str, env: &str, run: i64) -> Result<Vec<crate::seeded::SeededRow>, QueryError> {
        self.with_reader(|conn| crate::seeded::stale_on(conn, package, env, run).map_err(storage))
    }

    /// The build id of the done-mark of the build hook of `package`; `None` when the hook has not run to its end.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn build_done(&self, package: &str) -> Result<Option<String>, QueryError> {
        self.with_reader(|conn| crate::build_runs::done_on(conn, package).map_err(storage))
    }

    /// The (package, env) pairs that have the row `id` of `collection` in `_seeded`.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn seeded_owners(&self, collection: &str, id: &str) -> Result<Vec<(String, String)>, QueryError> {
        self.with_reader(|conn| crate::seeded::owners_on(conn, collection, id).map_err(storage))
    }

    /// The clean-up of a seed run (rulings 27 and 44): in system writes of at most 500 rows each, `Op::Delete` of each row of
    /// `rows` that exists, with the delete of its `_seeded` row of `env` in the same transaction. No hook runs; the schema's
    /// foreign-key actions apply, and the deletes leave tombstones. A delete that the schema refuses (`restrict`) and a
    /// row of a collection that the schema no longer has keep the row and its mark, and are listed in
    /// [`crate::seeded::CleanReport::kept`] (the caller logs `seed_clean_kept`); a row that is already gone loses only its
    /// mark. A row of a core collection (`users`) is left as it is: the caller removes a user through the auth operations.
    ///
    /// # Errors
    /// `WriteError` of the writer, for a failure that is no refusal of a delete.
    pub fn clean_seeded(&self, env: &str, rows: Vec<crate::seeded::SeededRow>) -> Result<crate::seeded::CleanReport, WriteError> {
        crate::seeded::clean(self, env, &rows)
    }

    /// Marks one row.
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn mark_seeded(&self, package: &str, env: &str, collection: &str, id: &str, run: i64) -> Result<(), WriteError> {
        let (package, env, collection, id) = (package.to_string(), env.to_string(), collection.to_string(), id.to_string());
        self.system_write(Vec::new(), move |tx| crate::seeded::mark_on(tx, &package, &env, &collection, &id, run).map_err(write_storage))?;
        Ok(())
    }

    /// The reentrant write of a seed of a Rust package (plan 4d, ruling 37), in one writer transaction outside the auth scope:
    /// the owned check of the row `collection`/`id` for (the package of `scope`, `env`), then `work(tx, exists)` with the layer
    /// of `scope` pushed around it, then the mark with the run `run`. A row that exists and that (package, `env`) does not own is
    /// refused with `seed_row_not_seeded` and the transaction rolls back, so a row that a user made, or that another package or
    /// environment seeded, is never written; a crash leaves no row with no mark. The check and the mark are static
    /// statements on `_seeded`. After `work`, the row `id` must exist; each `file` field that `work` set to a new file id
    /// gets its reference, with the checks of a record write except the owner check. A put that leaves the values of the row as they
    /// were changes only the mark: no new version, no new number and no commit event (the T5 ruling, as for `ctx.put`).
    /// Blocking: call it on a blocking thread.
    ///
    /// # Errors
    ///
    /// `seed_row_not_seeded`, `seed_put_no_row` (after `work`, no row has the id `id`; rolled back), `unknown_collection`, `collection_not_a_peer` (the package cannot name the collection),
    /// `package_scope` (the layer refused a statement of `work`), and the error of `work`.
    pub fn seed_put<T: Send + 'static>(
        &self,
        env: &str,
        run: i64,
        collection: &CollectionName,
        id: &str,
        scope: PackageScope,
        work: impl FnOnce(&rusqlite::Transaction<'_>, bool) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<T, WriteError> {
        if !self.schema().collections.contains_key(collection) {
            return Err(WriteError::UnknownCollection(collection.clone()));
        }
        if !scope.access.can_address(&scope.package, collection.package()) {
            return Err(WriteError::SeedPut {
                code: "collection_not_a_peer",
                message: format!("the package {} cannot name the collection {collection}: its package is not a peer", scope.package),
            });
        }
        let name = collection.clone();
        let (env, id) = (env.to_string(), RowId::from(id));
        let package = scope.package.to_string();
        let scope = Arc::new(scope);
        let served = self.served.clone();
        let (_, value) = self.system_write_job((false, true, ActorKind::System), None, Vec::new(), move |tx| {
            // On the writer thread: the schema of the tables that this transaction sees. An operation that ran after the
            // check above has replaced it before this job.
            let schema = served.snapshot().0;
            let Some(spec) = schema.collections.get(&name) else {
                return Err(WriteError::UnknownCollection(name));
            };
            // The engine's own read of the row; the layer of the scope is not pushed yet, so it judges only `work`.
            let old = read_row(tx, &name, spec, &id)?;
            let exists = old.is_some();
            let owned = crate::seeded::owned_on(tx, &package, &env, &name.to_string(), id.as_str()).map_err(write_storage)?;
            if exists && !owned {
                return Err(WriteError::SeedPut {
                    code: "seed_row_not_seeded",
                    message: format!("the row {id} of {name} exists and no seed of {package} in {env} owns it; a seed never changes it"),
                });
            }
            let value = scope.write_in(tx, |tx| work(tx, exists))?;
            // The mark names the row `id`: a work that left no such row (it wrote another id, or nothing) is refused.
            let Some(new) = read_row(tx, &name, spec, &id)? else {
                return Err(WriteError::SeedPut {
                    code: "seed_put_no_row",
                    message: format!("the work of the seed put of {name} wrote no row with the id {id}"),
                });
            };
            // A `file` field that `work` set gets its reference as a record write gives it (plan mail-2, ruling 32): the
            // statements of `work` cannot write `_file_refs`, and the commit refuses a file field with no reference. The
            // authority is full (the seed is a job of the operator), so the owner of the file is not checked; the other
            // checks of the attach run (the file exists, no row holds it, the size and the type of the field).
            crate::files::refs::attach_new(tx, &Authority::Full, &name, spec, &new, old.as_ref())?;
            crate::seeded::mark_on(tx, &package, &env, &name.to_string(), id.as_str(), run).map_err(write_storage)?;
            Ok(value)
        })?;
        Ok(value)
    }

    /// Removes the mark of one row for (`package`, `env`); `false` when it had none. The caller removes the user of a
    /// `users` mark through the auth operations (`clean_seeded` leaves the rows of core collections).
    ///
    /// # Errors
    /// `WriteError` of the writer.
    pub fn unmark_seeded(&self, package: &str, env: &str, collection: &str, id: &str) -> Result<bool, WriteError> {
        let (package, env, collection, id) = (package.to_string(), env.to_string(), collection.to_string(), id.to_string());
        let (_, removed) =
            self.system_write(Vec::new(), move |tx| crate::seeded::unmark_on(tx, &package, &env, &collection, &id).map_err(write_storage))?;
        Ok(removed)
    }

    /// `_seed_runs` of each environment, newest first.
    ///
    /// # Errors
    /// `QueryError` of SQLite.
    pub fn seed_runs(&self) -> Result<Vec<crate::seeded::SeedRunRow>, QueryError> {
        self.with_reader(|conn| crate::seeded::runs_on(conn).map_err(storage))
    }

    fn cron_command(&self, op: crate::cron::CronOp) -> Result<crate::cron::CronAnswer, DbError> {
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::Cron { op, span: crate::TraceContext::capture(), reply };
        self.writer.send(command).map_err(|_| DbError::from(&writer_gone()))?;
        answer.recv().map_err(|_| DbError::from(&writer_gone()))?
    }

    /// A receiver whose value goes up by one after each commit that added a job, after each enqueue outside a
    /// transaction that added one, and after each closure of [`Database::with_writer`] or [`Database::operation`] that
    /// wrote `_jobs`: the wake of the job runner. A rolled-back transaction does not change it.
    #[must_use]
    pub fn job_wake(&self) -> tokio::sync::watch::Receiver<u64> {
        self.wake.subscribe()
    }

    /// A receiver whose value goes up by one after each commit that wrote an `after` row (rulings 4 and 6 of g88): the
    /// wake of the after runner. A rolled-back write and a commit with no `after` row do not change it, and neither does
    /// a job.
    #[must_use]
    pub fn after_wake(&self) -> tokio::sync::watch::Receiver<u64> {
        self.after_wake.subscribe()
    }

    /// Replaces the `after` hooks that the commits of record writes read (ruling 4 of g88): each commit after the writer
    /// took the set writes one row of `_jobs` (kind `after`) for each change of a pair of `set` and each hook of that
    /// pair, in the transaction of the commit. `stamp` is the number of the generation of server code whose hooks `set`
    /// holds: the writer ignores a set with a `stamp` older than the stamp of its set, so that an older set never
    /// replaces a newer one. The call does not wait for the writer, so the pool can send it under the lock of its
    /// generation; the commands of the writer run in order, so a write sent after this call reads the set.
    pub fn set_after_hooks(&self, set: Arc<AfterSet>, stamp: u64) {
        let command = WriterCommand::AfterHooks { set, stamp, span: crate::TraceContext::capture() };
        if self.writer.send(command).is_err() {
            // A stopped writer commits nothing more, so no commit can miss the set.
            tracing::debug!(stamp, "the writer has stopped; the after hooks are not installed");
        }
    }

    /// A receiver of `_meta.seq`: the number of the newest commit that published changes (at open, the stored
    /// `_meta.seq`), or of the newest raise after changes with no `_seq` ([`raise_unstamped`]). The raises: a closure
    /// of [`Database::with_writer`] or [`Database::operation`] that changed a row (also when it panicked after the
    /// change), a down step of a migration, an uninstall (`uninstall::uninstall_on`), and [`Database::raise_horizon`].
    /// The writer reads `_meta.seq` before and after each closure, so a raise that the closure made itself moves the
    /// watch too. A rolled-back write does not change it. After a commit the value moves when the commit is durable and
    /// `on_commit` returned; after a raise, when the closure ended (the raise committed). When the database
    /// closes, the sender drops and `changed()` returns `Err`: a follower treats that as the end of the stream.
    #[must_use]
    pub fn commit_wake(&self) -> tokio::sync::watch::Receiver<u64> {
        self.commit_wake.subscribe()
    }

    /// Claims the next due row of the kind `kind` (spec 11.3): the waiting row of that kind with the lowest `run_at`
    /// (then id) whose `run_at` is at or before the writer's time becomes `running`, and its `attempts` goes up by one.
    /// `None` when no row of the kind is due. A row of the other kind is never claimed. The writer is single, so one
    /// claim gives a row to one run. A row whose full name is in `full_json` (a JSON array of `package NUL name` texts:
    /// the job names at their `concurrency`) is skipped.
    ///
    /// # Errors
    ///
    /// `storage` for a failure of SQLite; `server_busy` when the writer has stopped.
    pub fn claim_job(&self, kind: crate::jobs::JobKind, full_json: &str) -> Result<Option<crate::jobs::ClaimedJob>, WriteError> {
        match self.job_command(crate::jobs::JobCommand::Claim { kind, full: full_json.to_string() })? {
            crate::jobs::JobAnswer::Claimed(claimed) => Ok(claimed.map(|job| *job)),
            other => Err(write_storage(format!("the claim of a job got the answer {other:?}"))),
        }
    }

    /// Ends the run of the job `id` (spec 11.4): `Done` deletes the row; `Retry` sets it back to `waiting` at its time
    /// with its error; `Failed` sets it to `failed` with its error. The stored error is at most 8 KiB. A `Retry` of a
    /// keyed row whose twin (the same name and key) waits ends the row `replaced` instead (spec 11.1): the answer is
    /// then the id of the twin.
    ///
    /// # Errors
    ///
    /// `storage` for a failure of SQLite; `server_busy` when the writer has stopped.
    pub fn end_job(&self, id: &str, end: crate::jobs::JobEnd) -> Result<Option<String>, WriteError> {
        #[cfg(any(test, feature = "test-support"))]
        if self.refuse_job_ends.load(Ordering::SeqCst) {
            return Err(write_storage("refused for the test".to_string()));
        }
        match self.job_command(crate::jobs::JobCommand::End { id: id.to_string(), end })? {
            crate::jobs::JobAnswer::Ended(replaced_by) => Ok(replaced_by),
            other => Err(write_storage(format!("the end of a job got the answer {other:?}"))),
        }
    }

    /// While `on`, [`Database::end_job`] answers a storage error and does not touch the row.
    #[cfg(any(test, feature = "test-support"))]
    pub fn refuse_job_ends_for_tests(&self, on: bool) {
        self.refuse_job_ends.store(on, Ordering::SeqCst);
    }

    /// Sets each `running` row of the kind `kind` to `waiting` with `run_at = now`, or to `failed` when its attempts are
    /// at `limit_of(package, name)` (spec 11.5): the runs that a stop of the server cut. A row of the other kind is not
    /// touched. Returns the count, and the id of each row that it set to `failed`. The runner of the kind calls it before
    /// it starts.
    ///
    /// # Errors
    ///
    /// `storage` for a failure of SQLite; `server_busy` when the writer has stopped.
    pub fn recover_jobs(
        &self,
        kind: crate::jobs::JobKind,
        limit_of: &dyn Fn(&str, &str) -> u32,
    ) -> Result<(usize, Vec<String>), WriteError> {
        let running = self
            .with_reader(|conn| crate::jobs::running_rows(conn, kind).map_err(storage))
            .map_err(|error| write_storage(format!("the running jobs could not be read: {error}")))?;
        let decided: Vec<(String, bool)> =
            running.into_iter().map(|(id, package, name, attempts)| (id, attempts >= limit_of(&package, &name))).collect();
        let failed = decided.iter().filter(|(_, failed)| *failed).map(|(id, _)| id.clone()).collect();
        match self.job_command(crate::jobs::JobCommand::Recover(decided))? {
            crate::jobs::JobAnswer::Recovered(count) => Ok((count, failed)),
            other => Err(write_storage(format!("the recovery of the jobs got the answer {other:?}"))),
        }
    }

    /// The package, the name, the attempts and the error text of each `failed` row of either kind, a job or an `after`
    /// run (read on a reader connection): a fresh seed run reports them (plan 4d, ruling 9; ruling 11 of g88).
    ///
    /// # Errors
    ///
    /// A failure of SQLite; [`QueryError::Stopped`] when a stop round of the writer stopped the read.
    pub fn failed_jobs(&self) -> Result<Vec<(String, String, u32, String)>, QueryError> {
        self.with_reader(|conn| crate::jobs::failed_rows(conn).map_err(storage))
    }

    /// The `run_at` of the next waiting row of the kind `kind`, if one waits (read on a reader connection).
    ///
    /// # Errors
    ///
    /// A failure of SQLite; [`QueryError::Stopped`] when a stop round of the writer stopped the read.
    pub fn next_job_at(&self, kind: crate::jobs::JobKind) -> Result<Option<i64>, QueryError> {
        self.with_reader(|conn| crate::jobs::next_run_at(conn, kind).map_err(storage))
    }

    /// The count of the `waiting` after rows, at most `at_most` (read on a reader connection): the read stops at
    /// `at_most`, so that a long queue costs no more than the level that the caller checks (ruling 10 of g88).
    ///
    /// # Errors
    ///
    /// A failure of SQLite; [`QueryError::Stopped`] when a stop round of the writer stopped the read.
    pub fn waiting_after_rows(&self, at_most: usize) -> Result<usize, QueryError> {
        self.with_reader(|conn| crate::jobs::waiting_after(conn, at_most).map_err(storage))
    }

    /// A new stamp for [`Database::set_after_hooks`]: each call gives a larger one. A pool takes it under the lock of its
    /// current generation, just before it sends its set, so that the set of the pool that took the later stamp stays.
    #[must_use]
    pub fn next_after_stamp(&self) -> u64 {
        self.after_stamp.fetch_add(1, Ordering::SeqCst).saturating_add(1)
    }

    /// As [`Database::next_job_at`] for the kind `Job`, without the jobs whose full name is in `full_json` (as
    /// [`Database::claim_job`]).
    ///
    /// # Errors
    ///
    /// As [`Database::next_job_at`].
    pub fn next_job_at_free(&self, full_json: &str) -> Result<Option<i64>, QueryError> {
        self.with_reader(|conn| crate::jobs::next_run_at_free(conn, full_json).map_err(storage))
    }

    /// The first `limit` waiting jobs in run order, and true when more wait (read on a reader connection).
    ///
    /// # Errors
    ///
    /// A failure of SQLite; [`QueryError::Stopped`] when a stop round of the writer stopped the read.
    pub fn queued_jobs(&self, limit: usize) -> Result<(Vec<crate::jobs::QueuedJob>, bool), QueryError> {
        self.with_reader(|conn| crate::jobs::queued_rows(conn, limit).map_err(storage))
    }

    /// Sends one command of the job runner to the writer and waits for its answer.
    fn job_command(&self, command: crate::jobs::JobCommand) -> Result<crate::jobs::JobAnswer, WriteError> {
        let (reply, answer) = mpsc::channel();
        self.writer.send(WriterCommand::Jobs { command, span: crate::TraceContext::capture(), reply }).map_err(|_| writer_gone())?;
        answer.recv().map_err(|_| writer_gone())?
    }

    /// Blocks until the writer thread ends, and gives how: `Closed` after an orderly stop (`close`, the drop) or
    /// `Died` (a panic, or a connection that it cannot serve on). The owner of a server stops it at `Died`, so that its
    /// supervisor starts it again (part 1 fixes, M3). The caller blocks, so an async caller runs it on its blocking
    /// pool.
    pub fn wait_for_writer_end(&self) -> WriterEnd {
        self.life.wait()
    }

    /// A watch that waits for the end of the writer without holding the database alive.
    pub fn writer_watch(&self) -> WriterWatch {
        WriterWatch(self.life.clone())
    }

    /// Makes the writer thread panic: it dies (`WriterEnd::Died`), as a defect of the writer would make it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn kill_writer_for_tests(&self) {
        let _ = self.writer.send(WriterCommand::PanicForTests);
    }

    /// Stops the writer in order: it ends the command that runs, removes the mark of an open database, and ends its
    /// thread. Each later command of the writer fails with "the writer thread has stopped". A drop does the same.
    ///
    /// # Errors
    ///
    /// [`WriterError::Stopped`] when the writer had stopped already; [`WriterError::Storage`] when the mark could not
    /// be removed (the next open then replaces the database id, which is safe).
    pub fn close(&self) -> Result<(), WriterError> {
        let (reply, answer) = mpsc::channel();
        self.writer.send(WriterCommand::Shutdown { reply }).map_err(|_| WriterError::Stopped)?;
        answer.recv().map_err(|_| WriterError::Stopped)?
    }

    /// Ends the writer thread and leaves the mark, as a kill of the process does.
    ///
    /// # Panics
    ///
    /// When the writer thread panicked.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stop_unclean_for_tests(self) {
        // A writer that stopped already has no receiver; the join below still waits for its end.
        let _ = self.writer.send(WriterCommand::StopUnclean);
        if let Some(handle) = lock_or_inner(&self.writer_thread).take() {
            handle.join().expect("the writer thread ends");
        }
    }

    /// Sets the next reads on reader connections, in order: a read whose entry is `true` gives [`QueryError::Stopped`],
    /// as a read that a stop round stopped (spec 8.10), and runs no statement; a read whose entry is `false`, and each
    /// read after the script, runs. A step of a test that needs a read stopped at a known place.
    #[cfg(any(test, feature = "test-support"))]
    pub fn script_reads_for_tests(&self, script: &[bool]) {
        if let Ok(mut reads) = self.reads.lock() {
            reads.script = script.iter().copied().collect();
        }
    }

    /// Sends each statement of the next reads on reader connections to `trace` (`SQLITE_TRACE_STMT`), from their
    /// `BEGIN` to their `ROLLBACK`; `None` ends it. The trace runs on the thread of the read.
    #[cfg(any(test, feature = "test-support"))]
    pub fn trace_reads_for_tests(&self, trace: Option<fn(rusqlite::trace::TraceEvent<'_>)>) {
        if let Ok(mut reads) = self.reads.lock() {
            reads.trace = trace;
        }
    }

    /// Runs `PRAGMA optimize` (with `analysis_limit = 1000`) at once, on the writer thread, outside change capture: it
    /// writes `sqlite_stat1` only, with no change row, no sequence number and no commit. It logs one `sql_optimize`
    /// event. The server runs it after its migrations; the writer also runs it before a write batch when
    /// [`OPTIMIZE_INTERVAL`] has passed since the last run.
    ///
    /// # Errors
    ///
    /// A stopped writer, the read-only mode ([`WriterError::ReadOnly`]), or a SQLite failure ([`WriterError::Storage`]).
    pub fn optimize_now(&self) -> Result<OptimizeReport, WriterError> {
        self.not_on_writer()?;
        let (reply, answer) = mpsc::channel();
        self.writer.send(WriterCommand::Optimize { span: crate::TraceContext::capture(), reply }).map_err(|_| WriterError::Stopped)?;
        answer.recv().map_err(|_| WriterError::Stopped)?
    }

    /// Runs `work` as a read on a reader connection, as each read of the database runs; the error of `work` becomes a
    /// [`QueryError`] as the errors of the database's own reads do.
    ///
    /// # Errors
    ///
    /// [`QueryError::Stopped`] when a stop round interrupted a statement of `work`; any other error of `work` as
    /// [`QueryError::Storage`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_for_tests<T>(&self, work: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>) -> Result<T, QueryError> {
        self.with_reader(|conn| work(conn).map_err(storage))
    }

    /// The fragment of `collection` for `user` (`read_fragment::fragment`, made on a reader in one read): its text and
    /// its values (`?1` first).
    ///
    /// # Errors
    ///
    /// As `fragment`, as a [`DbError`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn fragment_for_tests(&self, user: &User, collection: &CollectionName) -> Result<(String, Vec<SqlValue>), DbError> {
        let (mut sqls, values, _) = self.fragments_for_tests(user, std::slice::from_ref(collection))?;
        Ok((sqls.pop().unwrap_or_default(), values))
    }

    /// The fragments of `collections`, in order, made in ONE read with one set of values and one cache: their texts,
    /// the values (`?1` first), and the count of the statements that the fragments ran on the reader (grant reads and
    /// folded `exists`).
    ///
    /// # Errors
    ///
    /// As `fragment`, as a [`DbError`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn fragments_for_tests(&self, user: &User, collections: &[CollectionName]) -> Result<(Vec<String>, Vec<SqlValue>, usize), DbError> {
        let schema = self.schema();
        self.with_reader(|conn| {
            let mut scope = crate::read_fragment::ReadScope::new(user.clone());
            let mut sqls = Vec::with_capacity(collections.len());
            for collection in collections {
                sqls.push(crate::read_fragment::fragment(conn, &schema, collection, &mut scope)?.sql);
            }
            Ok((sqls, scope.values().to_vec(), scope.reads()))
        })
        .map_err(|error| DbError::from(&error))
    }

    /// The fragment of `collection` for `user` in a statement whose text can raise, with the filter `seek` of
    /// `read.table`: its text and its values.
    ///
    /// # Errors
    ///
    /// As `fragment`, as a [`DbError`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn barred_fragment_for_tests(
        &self,
        user: &User,
        collection: &CollectionName,
        seek: Option<&Expr>,
    ) -> Result<(String, Vec<SqlValue>), DbError> {
        let schema = self.schema();
        self.with_reader(|conn| {
            let mut scope = crate::read_fragment::ReadScope::new(user.clone());
            scope.next_statement(true);
            let made = match seek {
                Some(seek) => crate::read_fragment::fragment_where(conn, &schema, collection, seek, &mut scope)?,
                None => crate::read_fragment::fragment(conn, &schema, collection, &mut scope)?,
            };
            Ok((made.sql, scope.values().to_vec()))
        })
        .map_err(|error| DbError::from(&error))
    }

    /// The rows of `SELECT * FROM <fragment>` for `user`, in one read (one reader, one `BEGIN`): each column as the JSON
    /// value of `db.sql` (a hidden field is null).
    ///
    /// # Errors
    ///
    /// As `fragment`, or a failed statement, as a [`DbError`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn fragment_rows_for_tests(&self, user: &User, collection: &CollectionName) -> Result<Vec<SqlRow>, DbError> {
        let schema = self.schema();
        self.with_reader(|conn| {
            let mut scope = crate::read_fragment::ReadScope::new(user.clone());
            let made = crate::read_fragment::fragment(conn, &schema, collection, &mut scope)?;
            crate::read_fragment::rows_for_tests(conn, &format!("SELECT * FROM {}", made.sql), scope.values())
        })
        .map_err(|error| DbError::from(&error))
    }

    /// One read statement as `user`, for code of the package of `scope`, in one read (one reader, one `BEGIN`): the
    /// assembly of `pieces` with `values` (`user_read::assemble`), its prepare under the read layer
    /// (`user_read::prepare_read`) and its rows (`user_read::run_all`, at most `MAX_SQL_RESULT_BYTES`). The progress
    /// handler stops it at the limit of `db.transaction`.
    ///
    /// # Errors
    ///
    /// The errors of the three steps, as a [`DbError`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_once_for_tests(
        &self,
        user: &User,
        scope: &SqlScope,
        pieces: &[crate::user_read::Piece],
        values: &[SqlValue],
    ) -> Result<Vec<SqlRow>, DbError> {
        self.user_read_once(user, scope, (pieces, values), (false, crate::raw_sql::MAX_SQL_RESULT_BYTES))
    }

    /// As [`Database::read_once_for_tests`], for a call whose memory holds an answer of at most `cap` bytes.
    ///
    /// # Errors
    ///
    /// As [`Database::read_once_for_tests`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn read_capped_for_tests(
        &self,
        user: &User,
        scope: &SqlScope,
        pieces: &[crate::user_read::Piece],
        values: &[SqlValue],
        cap: usize,
    ) -> Result<Vec<SqlRow>, DbError> {
        self.user_read_once(user, scope, (pieces, values), (false, cap))
    }

    /// As [`Database::read_once_for_tests`], with `user_read::explain` in place of the run: the rows of `EXPLAIN QUERY
    /// PLAN` (`id`, `parent`, `detail`).
    ///
    /// # Errors
    ///
    /// As [`Database::read_once_for_tests`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn explain_once_for_tests(
        &self,
        user: &User,
        scope: &SqlScope,
        pieces: &[crate::user_read::Piece],
        values: &[SqlValue],
    ) -> Result<Vec<SqlRow>, DbError> {
        self.user_read_once(user, scope, (pieces, values), (true, crate::raw_sql::MAX_SQL_RESULT_BYTES))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn user_read_once(
        &self,
        user: &User,
        scope: &SqlScope,
        (pieces, values): (&[crate::user_read::Piece], &[SqlValue]),
        (plan, cap): (bool, usize),
    ) -> Result<Vec<SqlRow>, DbError> {
        let schema = self.schema();
        let end = Deadline::after(self.timer.as_ref(), self.limits.db_transaction, Limit::DbTransaction);
        self.with_watched_reader(|conn, stopped| {
            let watch = crate::user_read::Watch { stopped: stopped.clone(), cancelled: Arc::default() };
            let _limits = match crate::user_read::ReadLimits::install(conn, cap) {
                Ok(limits) => limits,
                Err(error) => return Ok(Err(error)),
            };
            let mut ctx = crate::user_read::ReadContext::new(conn, schema, scope.clone(), user.clone());
            let (statement, names) = match crate::user_read::assemble(pieces, values, &mut ctx).and_then(|made| Ok((made, ctx.names()?))) {
                Ok(made) => made,
                Err(error) => return Ok(Err(error)),
            };
            let rows = if plan {
                crate::user_read::explain(conn, (&statement, &names), end, &self.timer, &watch)
            } else {
                crate::user_read::prepare_read(conn, (&statement, &names), end, &self.timer, &watch)
                    .and_then(|prepared| crate::user_read::run_all(conn, prepared, cap, end, &self.timer))
            };
            Ok(rows.map_err(RawFailure::into_db_error))
        })
        .map_err(|error| DbError::from(&error))?
    }

    /// Prepares `statement` on a reader under the read layer (`user_read::prepare_read`), with no scan and no assembly,
    /// and runs nothing: the second and third locks of a read as a user, for a statement built by hand.
    ///
    /// # Errors
    ///
    /// The refusals of `prepare_read`, as a [`DbError`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn prepare_statement_for_tests(&self, statement: crate::user_read::Statement) -> Result<(), DbError> {
        let end = Deadline::after(self.timer.as_ref(), self.limits.db_transaction, Limit::DbTransaction);
        self.with_watched_reader(|conn, stopped| {
            let watch = crate::user_read::Watch { stopped: stopped.clone(), cancelled: Arc::default() };
            let _limits = match crate::user_read::ReadLimits::install(conn, crate::raw_sql::MAX_SQL_RESULT_BYTES) {
                Ok(limits) => limits,
                Err(error) => return Ok(Err(error)),
            };
            let names = match crate::user_read::table_names(conn) {
                Ok(names) => Arc::new(names),
                Err(error) => return Ok(Err(DbError::from(&storage(error)))),
            };
            Ok(crate::user_read::prepare_read(conn, (&statement, &names), end, &self.timer, &watch)
                .map(drop)
                .map_err(RawFailure::into_db_error))
        })
        .map_err(|error| DbError::from(&error))?
    }

    /// One raw statement of server code, outside a transaction (spec section 6.5), with full authority and under
    /// the authorizer (`crate::raw_sql`). The text is prepared on a reader first: a read-only statement
    /// (`sqlite3_stmt_readonly`) runs there, in the reader's transaction; any other statement runs on the writer as
    /// its own write transaction (`begin_batch`, the statement, `finish_batch`), so it gets a sequence number and one
    /// [`Commit`] when it changed a row, and none when it changed nothing. Raw SQL runs no hook and no validation of
    /// the record path; each row that it leaves in a collection must still be one that the change feed can send. The
    /// progress handler stops the statement at the limit of `db.transaction` (`HookLimits::db_transaction`) from its
    /// start. `origin` is the origin of the commit.
    ///
    /// # Errors
    ///
    /// `forbidden_sql` (the authorizer, or not exactly one statement with a value for each `?`), `invalid_row`,
    /// `conflict`, `too_many_rows`, `hook_timeout` (the limit, with `reason` `db_transaction`), `storage`. The
    /// message is for server code, which is trusted: it can hold SQLite's message. It never goes to a client as it is
    /// (spec section 14.2).
    pub fn sql(&self, origin: Origin, text: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, DbError> {
        self.raw(origin, (text, params), None, None).map(|(_, rows)| rows)
    }

    /// [`Database::sql`] for a call that can end while its statement waits or runs (spec 8.9, `WriteClaim`): a write
    /// that the writer has not begun when the caller gives `claim` up does not run, and one that the caller abandons
    /// before its commit step rolls back. A read-only statement runs on a reader, as in `sql`. `scope` is the package of
    /// the statement: a table that the package cannot address is refused with `sql_not_a_peer`.
    ///
    /// # Errors
    ///
    /// As [`Database::sql`], `sql_not_a_peer`, and `server_error` for a caller that had ended.
    pub fn sql_unless_gone(
        &self,
        origin: Origin,
        (text, params): (&str, &[SqlValue]),
        claim: Arc<WriteClaim>,
        scope: Option<SqlScope>,
    ) -> Result<Vec<SqlRow>, DbError> {
        self.raw(origin, (text, params), Some(claim), scope).map(|(_, rows)| rows)
    }

    /// [`Database::sql_unless_gone`] that also gives the sequence number of the commit that the statement made. It is
    /// `None` for a statement that ran on a reader and for a statement that changed no row (no change, no commit).
    ///
    /// # Errors
    ///
    /// As [`Database::sql_unless_gone`].
    pub fn sql_unless_gone_with_seq(
        &self,
        origin: Origin,
        (text, params): (&str, &[SqlValue]),
        claim: Arc<WriteClaim>,
        scope: Option<SqlScope>,
    ) -> Result<(Option<u64>, Vec<SqlRow>), DbError> {
        self.raw(origin, (text, params), Some(claim), scope)
    }

    fn raw(
        &self,
        origin: Origin,
        (text, params): (&str, &[SqlValue]),
        claim: Option<Arc<WriteClaim>>,
        scope: Option<SqlScope>,
    ) -> Result<(Option<u64>, Vec<SqlRow>), DbError> {
        let end = Deadline::after(self.timer.as_ref(), self.limits.db_transaction, Limit::DbTransaction);
        let auth_triggers = self.guard.get().map_or(&[][..], |guard| guard.triggers);
        let read = self
            .with_reader_parts(false, |conn, stopped, triggers| {
                let scope = scope.as_ref().map(|scope| (scope, triggers));
                Ok(prepare_raw(conn, text, params, end, &self.timer, (Some(stopped), None), auth_triggers, scope)
                    .and_then(|prepared| if prepared.readonly() { prepared.run(None).map(Some) } else { Ok(None) }))
            })
            .map_err(|error| DbError::from(&error))?;
        if let Some(rows) = read.map_err(RawFailure::into_db_error)? {
            return Ok((None, rows));
        }
        let (reply, answer) = mpsc::channel();
        let command =
            SqlCommand { origin, text: text.into(), params: params.to_vec(), claim, scope, span: crate::TraceContext::capture(), reply };
        let stopped = || DbError::from(&writer_gone());
        self.writer.send(WriterCommand::Sql(Box::new(command))).map_err(|_| stopped())?;
        answer.recv().map_err(|_| stopped())?
    }

    /// The time of the writer's clock, in milliseconds since the Unix epoch: the clock that stamps a write key and that the trim reads.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Runs `work` on the writer thread with its connection, between two write batches, and returns
    /// its result. For the migration runner and set-up; not for serving clients.
    ///
    /// Change capture is off while `work` runs: its writes make no commit of their rows, get no `_seq`, and
    /// leave nothing for the next commit. After a change of a row of a collection, the sequence number
    /// moves up by 1 and the horizon follows it ([`raise_unstamped`]), so each older cursor gets a full
    /// read and not an empty delta; the commit watch takes the number. The raise is not a commit: `on_commit`
    /// does not get it, and a write with no net change still answers the number of the last commit.
    /// A closure that changes no such row moves neither. Afterwards, also when
    /// `work` panicked, the writer rolls back a transaction that `work` left open, turns foreign keys and
    /// recursive triggers on again if `work` turned them off, and reads the table columns again, for the tables that `work`
    /// made or changed. When `work` wrote `_jobs`, the job runner wakes (`Database::job_wake`) before the call returns.
    ///
    /// # Errors
    ///
    /// [`WriterError::Panicked`] when `work` panics (the writer keeps running), [`WriterError::Columns`]
    /// when the columns cannot be read afterwards, and [`WriterError::Stopped`], also when the
    /// connection cannot be restored: the writer thread then stops, and every later call fails.
    pub fn with_writer<T: Send + 'static>(&self, work: impl FnOnce(&mut Connection) -> T + Send + 'static) -> Result<T, WriterError> {
        self.not_on_writer()?;
        let (reply, answer) = mpsc::channel();
        let (done, status) = mpsc::channel();
        let job: Box<dyn FnOnce(&mut Connection) + Send> = Box::new(move |conn| {
            let _ = reply.send(work(conn));
        });
        self.writer.send(WriterCommand::Run { job, span: crate::TraceContext::capture(), done }).map_err(|_| WriterError::Stopped)?;
        status.recv().map_err(|_| WriterError::Stopped)??;
        answer.recv().map_err(|_| WriterError::Stopped)
    }

    /// One writer command for a package operation (ruling 17 of plan 4c): the client writes that come after it wait in
    /// the writer's queue until it ends, and then meet the new schema.
    ///
    /// On the writer thread, `work` runs in the system scope (the auth scope, so a migration can turn the foreign keys
    /// off and change a private table after the guard) with change capture off, on the closure path of
    /// [`Database::with_writer`]: afterwards the writer rolls back a transaction that `work` left open, restores the
    /// pragmas and the defensive setting, raises the horizon when `work` changed a row, and sets the authorizer chain
    /// again. When `work` gives `Ok` (it committed), the writer installs `next` (the schema of the writer and of the
    /// readers, the tables of the change capture, the file fields, the record layer of the packages, and the columns)
    /// and then calls `swap`, both before it takes the next command. When `work` gives `Err` or panics, nothing is
    /// installed and `swap` is not called.
    ///
    /// The contract of `work`: it gives `Err` (or panics) only when its transaction rolled back, and `Ok` only when it
    /// committed. A work that commits and then gives `Err` leaves new tables under the old schema, which nothing here
    /// can see. When the columns of `next` cannot be read after a committed work, the writer stops (as for a connection
    /// that cannot be restored): nothing is installed, `swap` does not run, and the next start reads the schema again.
    ///
    /// `swap` runs on the writer thread: it must only replace values in memory, and it must not take a lock that a
    /// caller of the writer can hold while it waits for its answer.
    ///
    /// # Errors
    ///
    /// [`OperationError::Work`] with the error of `work`. [`OperationError::Writer`]: `OnWriterThread` for a call from the
    /// writer thread; `Stopped` when the writer has stopped or stops now; `Panicked` when `work` panicked, or when `swap`
    /// panicked (its text then also holds an earlier error of the end of the closure); and `Storage` when the end of the
    /// closure (the horizon, the marker) failed after a `work` that gave `Ok`: `next` is then installed and `swap` ran,
    /// because the commit stands.
    pub fn operation<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, String> + Send + 'static,
        next: NextGeneration,
        swap: impl FnOnce() + Send + 'static,
    ) -> Result<T, OperationError> {
        self.not_on_writer()?;
        let (reply, answer) = mpsc::channel();
        let job: Box<dyn FnOnce(&mut Connection) -> bool + Send> = Box::new(move |conn| {
            let result = work(conn);
            let worked = result.is_ok();
            let _ = reply.send(result);
            worked
        });
        let (done, status) = mpsc::channel();
        let command =
            WriterCommand::Operation { job, next: Box::new(next), swap: Box::new(swap), span: crate::TraceContext::capture(), done };
        self.writer.send(command).map_err(|_| WriterError::Stopped)?;
        let status = status.recv().map_err(|_| WriterError::Stopped)?;
        // The job sent its result before `done`, or it did not run (or panicked) and sent nothing: the receive does not wait.
        match answer.recv() {
            Ok(Err(message)) => Err(OperationError::Work(message)),
            Ok(Ok(value)) => status.map(|()| value).map_err(OperationError::from),
            Err(_) => Err(OperationError::Writer(status.err().unwrap_or(WriterError::Stopped))),
        }
    }

    /// A write batch of the server (part 1c, spec 5.4): no row rule, no field write rule and no hook run (the ops have
    /// full authority and no session, see `system_batch`), except the seat hooks of an op of `users` that grants a seat
    /// (`crate::seat`); the type and required-field checks run, and the change capture is on, as for
    /// [`Database::write`]. `also` runs on
    /// the same transaction after the ops, so that its SQL on private tables commits with them or not at all. The
    /// transaction runs in the auth scope. Returns the commit's number and the value of `also`. With no op, and no row
    /// of a collection that `also` changed, nothing commits as a new number: the current number comes back.
    ///
    /// # Errors
    ///
    /// The errors of a write batch, the error of `also` (the batch then rolls back), and `storage` when `also` panics.
    pub fn system_write<T: Send + 'static>(
        &self,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_as(ActorKind::System, ops, also)
    }

    /// [`Database::system_write`] whose audit rows record the actor kind `kind`: `cli` for an op of the control socket
    /// (`ferrobase auth`). A kind of `user` is recorded as `system`: a system write has no user.
    ///
    /// # Errors
    ///
    /// The errors of [`Database::system_write`].
    pub fn system_write_as<T: Send + 'static>(
        &self,
        kind: ActorKind,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_job((true, false, kind), None, ops, also)
    }

    /// A system write with no op, as the write of a Rust package (`crate::package_scope`): the same transaction and
    /// change capture as [`Database::system_write`], but outside the auth scope, so the guard of the auth tables and of
    /// the `users` columns holds for it.
    pub(crate) fn package_write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_job((false, false, ActorKind::System), None, Vec::new(), work)
    }

    /// [`Database::system_write`] with the check `first`, which runs in the same transaction before each op: it reads
    /// the rows as they are before the write, so a check and the write that it allows commit together, and no change
    /// can come between them (review 20, item 1). An error of `first` rolls the batch back.
    ///
    /// # Errors
    ///
    /// The errors of [`Database::system_write`], and the error of `first`.
    pub fn system_write_checked<T: Send + 'static>(
        &self,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(), WriteError> + Send + 'static,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_checked_as(ActorKind::System, first, ops, also)
    }

    /// [`Database::system_write_checked`] whose audit rows record the actor kind `kind` ([`Database::system_write_as`]).
    ///
    /// # Errors
    ///
    /// The errors of [`Database::system_write_checked`].
    pub fn system_write_checked_as<T: Send + 'static>(
        &self,
        kind: ActorKind,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(), WriteError> + Send + 'static,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_checked_by(kind, None, first, ops, also)
    }

    /// [`Database::system_write_checked_as`] that a signed-in user caused (`by`: a manager or a superuser on an admin
    /// route). The commit's origin has `by` as its caller: an `after` hook sees it as its `user`, the audit rows record
    /// the kind `user` with its id (in place of `kind`), and the seat check of a write with no cause names it. The
    /// authority stays full. `None` is [`Database::system_write_checked_as`].
    ///
    /// # Errors
    ///
    /// The errors of [`Database::system_write_checked`].
    pub fn system_write_checked_by<T: Send + 'static>(
        &self,
        kind: ActorKind,
        by: Option<User>,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(), WriteError> + Send + 'static,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_cause((true, false, kind, by), (Some(Box::new(first)), None), ops, also)
    }

    /// A user delete with its offboard (plan offboard, D2, D3 and rulings F1, C2, C3, C5), in one transaction:
    /// 1. `first` runs in the auth scope: the check of the delete, which gives the parties ([`OffboardParties`]).
    /// 2. Outside the auth scope: the `before` steps of `plan`, in package-name order; then, with a new owner, core writes
    ///    it into each declared reassign field (`Schema::offboard_fields`) of each row that points at the leaver (one
    ///    validated update for each row, full authority, no rules, no hooks, change capture on); then the main steps, in
    ///    package-name order. Core checks the counts that each step gives back.
    /// 3. In the auth scope again: the ops (full authority, no session), then `also` with the report.
    ///
    /// The commit runs no `beforeCommit` hook. Its `after` hooks run after the commit, with `user` = the signed-in
    /// caller of R44, and null for the CLI, a seed, `auth.admin.remove` and a self-delete. A dry run (`OffboardParties::dry_run`) runs all of it
    /// and then rolls back: nothing commits and nothing is published. Returns the commit's number (`None` for a dry run)
    /// and the value of `also`.
    ///
    /// The commit writes the audit rows of each change of a registered collection: the reassign, the writes of the steps
    /// and the ops. Their actor is `system`; [`Database::offboard_write_as`] gives another. A dry run writes none.
    ///
    /// # Errors
    ///
    /// The error of `first`, of an update of the reassign (a unique clash gives [`WriteError::ReassignConflict`]), of an op
    /// or of `also`; [`WriteError::Offboard`] when a step refused or failed or gave bad counts; `storage` for a panic. Each
    /// rolls the whole write back.
    pub fn offboard_write<T: Send + 'static>(
        &self,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<OffboardParties, WriteError> + Send + 'static,
        plan: OffboardPlan,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>, &OffboardReport) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(Option<u64>, T), WriteError> {
        let system = AuditActor { kind: ActorKind::System, user: None, named: false };
        self.offboard_write_as(system, first, plan, ops, also)
    }

    /// [`Database::offboard_write`] whose audit rows record `actor`: the kind `cli` for a delete of the control socket,
    /// and a user for a delete that a user started. When `actor.named` is true, the commit checks the user against
    /// `users` and refuses a disabled or deleted one (`unknown_actor`), as for `Origin::actor`. When it is false, the
    /// commit records the user with no check, as it records the caller of a session.
    ///
    /// # Errors
    ///
    /// The errors of [`Database::offboard_write`]; `unknown_actor` for a named actor that is not an enabled, not-deleted
    /// user.
    pub fn offboard_write_as<T: Send + 'static>(
        &self,
        actor: AuditActor,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<OffboardParties, WriteError> + Send + 'static,
        plan: OffboardPlan,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>, &OffboardReport) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(Option<u64>, T), WriteError> {
        self.offboard_write_by(actor, None, first, plan, ops, also)
    }

    /// [`Database::offboard_write_as`] that a signed-in user caused (`by`: a manager or a superuser on R44, plan
    /// small-fixes-6, Task 3). The published commit has `by` as the caller of its origin, so an `after` hook sees it as
    /// its `user`. `actor` alone gives the actor of the audit rows. The authority stays full. `None` is
    /// [`Database::offboard_write_as`].
    ///
    /// # Errors
    ///
    /// The errors of [`Database::offboard_write_as`].
    pub fn offboard_write_by<T: Send + 'static>(
        &self,
        actor: AuditActor,
        by: Option<User>,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<OffboardParties, WriteError> + Send + 'static,
        plan: OffboardPlan,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>, &OffboardReport) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(Option<u64>, T), WriteError> {
        self.not_on_writer().map_err(|error| WriteError::Storage(error.to_string()))?;
        let (value_tx, value_rx) = mpsc::channel();
        let also: ReportJob = Box::new(move |tx, report| {
            let value = also(tx, report)?;
            let _ = value_tx.send(value);
            Ok(())
        });
        let (reply, answer) = mpsc::channel();
        let span = crate::TraceContext::capture();
        let command = WriterCommand::Offboard { actor, caller: by, first: Box::new(first), plan, ops, also, span, reply };
        self.writer.send(command).map_err(|_| WriteError::Storage("the writer thread has stopped".into()))?;
        let seq = answer.recv().map_err(|_| WriteError::Storage("the writer thread stopped during the write".into()))??;
        let value = value_rx.recv().map_err(|_| WriteError::Storage("the offboard write gave no value".into()))?;
        Ok((seq, value))
    }

    /// [`Database::system_write_checked`] with the cause of the seat check (`crate::seat`): each insert of `users` of
    /// the write that grants a seat runs the seat hooks with the kind `cause.kind`, and each op with the actor
    /// `cause.actor`. An update gets its kind from the change. The other system writes run the same check with the kind
    /// `create` and the actor `system`. A write with no check passes `|_| Ok(())` as `first`. Its audit rows record the
    /// actor kind `cli` when `cause.actor` is the command line, else `system` (this write has no user; see
    /// [`Database::system_write_seated_by`] for a write that a signed-in user caused).
    ///
    /// # Errors
    ///
    /// The errors of [`Database::system_write_checked`], `seat_refused` (the app refused a seat) and `seat_check_failed`
    /// (the seat rule could not be checked). Each rolls the whole write back.
    pub fn system_write_seated<T: Send + 'static>(
        &self,
        cause: crate::seat::SeatCause,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(), WriteError> + Send + 'static,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_seated_by(cause, None, first, ops, also)
    }

    /// [`Database::system_write_seated`] that a signed-in user caused (`by`), as
    /// [`Database::system_write_checked_by`]: the commit's origin has `by` as its caller, and its audit rows record the
    /// kind `user` with its id. `None` is [`Database::system_write_seated`].
    ///
    /// # Errors
    ///
    /// The errors of [`Database::system_write_seated`].
    pub fn system_write_seated_by<T: Send + 'static>(
        &self,
        cause: crate::seat::SeatCause,
        by: Option<User>,
        first: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(), WriteError> + Send + 'static,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        let kind = match cause.actor {
            crate::seat::SeatActor::Cli => ActorKind::Cli,
            crate::seat::SeatActor::User(_) | crate::seat::SeatActor::Package(_) | crate::seat::SeatActor::System => ActorKind::System,
        };
        self.system_write_cause((true, false, kind, by), (Some(Box::new(first)), Some(cause)), ops, also)
    }

    /// `in_scope` runs the batch in the auth scope; `quiet_unchanged` is true for a seed put; `kind` is the actor kind of
    /// its audit rows (`WriterCommand::System`).
    fn system_write_job<T: Send + 'static>(
        &self,
        (in_scope, quiet_unchanged, kind): (bool, bool, ActorKind),
        first: Option<AlsoJob>,
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.system_write_cause((in_scope, quiet_unchanged, kind, None), (first, None), ops, also)
    }

    /// [`Database::system_write_job`] with the caller of the write and the cause of the seat check. The seat session is
    /// taken here, on the caller's thread, before the writer holds the transaction, and only when an op is an insert or
    /// update of `users`.
    fn system_write_cause<T: Send + 'static>(
        &self,
        (in_scope, quiet_unchanged, kind, caller): (bool, bool, ActorKind, Option<User>),
        (first, cause): (Option<AlsoJob>, Option<crate::seat::SeatCause>),
        ops: Vec<Op>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, WriteError> + Send + 'static,
    ) -> Result<(u64, T), WriteError> {
        self.not_on_writer().map_err(|error| WriteError::Storage(error.to_string()))?;
        let (value_tx, value_rx) = mpsc::channel();
        let also: AlsoJob = Box::new(move |tx| {
            let value = also(tx)?;
            let _ = value_tx.send(value);
            Ok(())
        });
        let seat = crate::seat::SeatSlot::take(self.seat_source().as_ref(), &ops);
        let (reply, answer) = mpsc::channel();
        let span = crate::TraceContext::capture();
        self.writer
            .send(WriterCommand::System { in_scope, quiet_unchanged, kind, caller, first, ops, also, seat, cause, span, reply })
            .map_err(|_| WriteError::Storage("the writer thread has stopped".into()))?;
        let seq = answer.recv().map_err(|_| WriteError::Storage("the writer thread stopped during the write".into()))??;
        let value = value_rx.recv().map_err(|_| WriteError::Storage("the system write gave no value".into()))?;
        Ok((seq, value))
    }

    /// Names the tables and the `users` columns that only the auth scope can use, on the writer and on each reader.
    /// The auth crate calls it one time, after it made its tables. Rows that a stop left in the changes table go to
    /// [`Options::on_user_changes`] now.
    ///
    /// # Errors
    ///
    /// [`WriterError::Stopped`] when the writer has stopped, and a storage error of the first drain.
    pub fn guard_auth(&self, guard: AuthGuard) -> Result<(), WriterError> {
        // The changes table goes into the text of the drain statement: only a plain name is taken.
        let plain = |name: &str| name.starts_with('_') && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !plain(guard.changes_table) || !guard.private_tables.contains(&guard.changes_table) {
            return Err(WriterError::Guard(format!(
                "the changes table {:?} must be a private table with a name of `_[a-z0-9_]*`",
                guard.changes_table
            )));
        }
        // The marks table goes into the text of the insert of a marked batch: the same rule.
        if !plain(guard.marks_table) || !guard.private_tables.contains(&guard.marks_table) {
            return Err(WriterError::Guard(format!(
                "the marks table {:?} must be a private table with a name of `_[a-z0-9_]*`",
                guard.marks_table
            )));
        }
        self.not_on_writer()?;
        if self.guard.get_or_init(|| guard) != &guard {
            return Err(WriterError::Guard("the database has another auth guard already".into()));
        }
        let (done, status) = mpsc::channel();
        self.writer.send(WriterCommand::Guard { guard, done }).map_err(|_| WriterError::Stopped)?;
        status.recv().map_err(|_| WriterError::Stopped)?
    }

    /// `Err` on the writer thread of this database: a command sent from there would wait for its own answer.
    fn not_on_writer(&self) -> Result<(), WriterError> {
        if std::thread::current().id() == self.writer_thread_id { Err(WriterError::OnWriterThread) } else { Ok(()) }
    }

    /// The decision of the guard for one authorizer call: `Ok` lets it pass. MERGE NOTE (ruling R-i, fact B20 note 3):
    /// SQLite has one authorizer for each connection. The raw SQL of sub-project 3a must call this function first from
    /// its own authorizer, and must never set `authorizer(None)`: that would remove the guard.
    ///
    /// # Errors
    ///
    /// [`Denied`] with the table and the column that the action would use outside the auth scope.
    pub fn auth_guard(guard: &AuthGuard, in_scope: bool, context: &rusqlite::hooks::AuthContext<'_>) -> Result<(), Denied> {
        crate::guard::decide(guard, in_scope, context)
    }

    /// Asks the writer to give each row of the changes table again at its next write path (review 15, item 1): the
    /// auth crate calls it when the effect of a change failed, so the change is tried again at the next commit.
    pub fn user_changes_again(&self) {
        self.again.store(true, Ordering::SeqCst);
    }

    /// Runs `work` on a reader connection inside the auth scope: it may read the private tables.
    ///
    /// # Errors
    ///
    /// A storage error of the reader, or the error of `work`.
    pub fn auth_read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, QueryError> {
        self.with_reader_in(true, |conn| work(conn).map_err(|error| storage(crate::guard::explain(error))))
    }

    /// Runs `work` on a reader connection outside the auth scope, as the raw reads of server code will (sub-project 3).
    /// For tests of the guard.
    ///
    /// # Errors
    ///
    /// A storage error of the reader, or the error of `work`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reader_read<T>(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, QueryError> {
        self.with_reader_in(false, |conn| work(conn).map_err(|error| storage(crate::guard::explain(error))))
    }

    /// Takes a reader from the pool, or opens one more when all are in use. Afterwards the pool keeps the
    /// reader, unless it holds `MAX_IDLE_READERS` already: then the reader closes.
    ///
    /// The read is in the registry of the reads that run while it holds its view: a stop round of the writer (spec
    /// section 8.10) interrupts the statement that runs, which then fails as [`QueryError::Stopped`] (`storage`).
    /// A read between two statements at a round is not stopped: its later statements run, and their own errors stay.
    ///
    /// After `shutdown` began, a read still works, on a connection that closes when the read ends.
    pub(crate) fn with_reader<T>(&self, work: impl FnOnce(&Connection) -> Result<T, QueryError>) -> Result<T, QueryError> {
        self.with_watched_reader(|conn, _| work(conn))
    }

    /// As `with_reader`; `work` also gets the flag that a stop round sets, for a read that reads its own errors.
    pub(crate) fn with_watched_reader<T>(
        &self,
        work: impl FnOnce(&Connection, &Arc<AtomicBool>) -> Result<T, QueryError>,
    ) -> Result<T, QueryError> {
        self.with_watched_reader_in(false, work)
    }

    /// As [`Database::with_reader`], in the auth scope when `in_scope` is set.
    fn with_reader_in<T>(&self, in_scope: bool, work: impl FnOnce(&Connection) -> Result<T, QueryError>) -> Result<T, QueryError> {
        self.with_watched_reader_in(in_scope, |conn, _| work(conn))
    }

    /// As [`Database::with_watched_reader`], in the auth scope when `in_scope` is set.
    fn with_watched_reader_in<T>(
        &self,
        in_scope: bool,
        work: impl FnOnce(&Connection, &Arc<AtomicBool>) -> Result<T, QueryError>,
    ) -> Result<T, QueryError> {
        self.with_reader_parts(in_scope, |conn, stopped, _| work(conn, stopped))
    }

    /// As [`Database::with_watched_reader`], in the auth scope when `in_scope` is set; `work` also gets the map of
    /// triggers that the reader keeps (raw SQL by package). A reader gets the guard (in the authorizer chain of its
    /// connection) before its first use after [`Database::guard_auth`].
    fn with_reader_parts<T>(
        &self,
        in_scope: bool,
        work: impl FnOnce(&Connection, &Arc<AtomicBool>, &TriggerMap) -> Result<T, QueryError>,
    ) -> Result<T, QueryError> {
        #[cfg(any(test, feature = "test-support"))]
        if self.reads.lock().map_err(storage)?.script.pop_front() == Some(true) {
            return Err(QueryError::Stopped);
        }
        let _in_use = ReaderInUse::take(self);
        let mut reader = self.take_reader().map_err(|e| storage(chain_text(&e)))?;
        if let (Some(guard), false) = (self.guard.get(), reader.guarded) {
            crate::guard::install_chain(&reader.conn, Some(*guard), &reader.scope);
            reader.guarded = true;
        }
        let conn = &reader.conn;
        #[cfg(any(test, feature = "test-support"))]
        let traced = self.reads.lock().map_err(storage)?.trace;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(trace) = traced {
            conn.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT, Some(trace));
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let entry = {
            let mut reads = self.reads.lock().map_err(storage)?;
            let entry = reads.next;
            reads.next += 1;
            reads.running.insert(entry, RunningRead::new(conn.get_interrupt_handle(), stopped.clone()));
            entry
        };
        let result = (|| {
            let _scope = in_scope.then(|| reader.scope.enter());
            conn.execute_batch("BEGIN DEFERRED").map_err(storage)?;
            let out = work(conn, &stopped, &reader.triggers);
            // Out of the registry before the end of the transaction: no later round interrupts the `ROLLBACK`.
            self.reads.lock().map_err(storage)?.running.remove(&entry);
            let ended = conn.execute_batch("ROLLBACK").map_err(storage);
            let out = out?;
            ended?;
            Ok(out)
        })();
        if in_scope {
            // A statement that the scope let pass must not be found again in the cache outside it.
            conn.flush_prepared_statement_cache();
        }
        // Also when `BEGIN` failed; under the lock, so that no round interrupts the connection after this.
        match self.reads.lock() {
            Ok(mut reads) => reads.running.remove(&entry),
            Err(poisoned) => poisoned.into_inner().running.remove(&entry),
        };
        #[cfg(any(test, feature = "test-support"))]
        if traced.is_some() {
            conn.trace_v2(rusqlite::trace::TraceEventCodes::empty(), None);
        }
        // A connection that failed to end its transaction is not safe to reuse.
        if !conn.is_autocommit() || self.lock_use().closing {
            return result;
        }
        self.keep_reader(reader);
        result
    }

    /// A reader of the current statistics generation: one of the pool, or a new one. A pooled reader of an older
    /// generation is closed here, so that no read plans with statistics older than the last optimize that analyzed a
    /// table. A reader in use keeps its snapshot and its statistics until it comes back.
    fn take_reader(&self) -> Result<Reader, OpenError> {
        // Read before the open: a raise during the open gives the new reader the older number, and it is only closed
        // sooner.
        let current = self.stats.load(std::sync::atomic::Ordering::SeqCst);
        loop {
            // The guard of the pool ends at this statement: an old reader is closed outside the lock.
            let popped = lock_or_inner(&self.readers).pop();
            let Some(reader) = popped else { break };
            if reader.stats >= current {
                return Ok(reader);
            }
            drop(reader);
        }
        #[cfg(any(test, feature = "test-support"))]
        self.readers_opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        open_reader(&self.dir, current)
    }

    /// Puts `reader` back in the pool, unless the pool holds `max_idle` readers already (a burst opens readers beyond
    /// the bound; they close here) or an optimize analyzed a table since the reader was opened: then it closes.
    fn keep_reader(&self, reader: Reader) {
        if reader.stats < self.stats.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut readers = lock_or_inner(&self.readers);
        if readers.len() < self.reader_sizes.max_idle {
            readers.push(reader);
        }
    }

    /// The readers that the pool opened since the open of the database (not the readers of the open itself).
    #[cfg(any(test, feature = "test-support"))]
    pub fn readers_opened_for_tests(&self) -> u64 {
        self.readers_opened.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn lock_use(&self) -> std::sync::MutexGuard<'_, ReaderUse> {
        // Two counters with no invariant that a panic can break half way.
        self.use_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The connections of the database that are open now: the writer's (while its thread runs), the readers of the
    /// pool and the readers that a query holds. 0 after `shutdown`, when no read runs.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_connections(&self) -> usize {
        let writer = lock_or_inner(&self.writer_thread).as_ref().map_or(0, |thread| usize::from(!thread.is_finished()));
        // One lock at a time: `idle_readers_when_free_for_tests` takes the use count and then the pool.
        let in_use = self.lock_use().in_use;
        writer + lock_or_inner(&self.readers).len() + in_use
    }

    /// Waits until no read holds a reader, at most `guard` (the hang guard of a test); true when none does. A reader that
    /// a read gives back is in the pool before its read stops counting.
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait_readers_free_for_tests(&self, guard: Duration) -> bool {
        let state = self.lock_use();
        let (state, _) =
            self.use_changed.wait_timeout_while(state, guard, |state| state.in_use > 0).unwrap_or_else(std::sync::PoisonError::into_inner);
        state.in_use == 0
    }

    /// The readers that the pool holds idle at a moment when no read holds a reader: waits for that moment at most
    /// `guard` (the hang guard of a test), and `None` when a read still holds one then. The count is read while the lock
    /// of the use count is held, so no read takes a reader between the wait and the count (a read counts itself in before
    /// it takes a reader, and gives the reader back before it counts itself out). An instant count
    /// (`idle_readers_for_tests`) also sees the readers that background reads hold at that instant.
    #[cfg(any(test, feature = "test-support"))]
    pub fn idle_readers_when_free_for_tests(&self, guard: Duration) -> Option<usize> {
        let state = self.lock_use();
        let (state, _) =
            self.use_changed.wait_timeout_while(state, guard, |state| state.in_use > 0).unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.in_use == 0).then(|| lock_or_inner(&self.readers).len())
    }

    /// Begins a read with SQL as `user`, for code of the package of `scope` (design section 7 of plan user-sql-read). A
    /// blocking task takes one reader for the life of the read and serves the requests of the handle in order, in one
    /// snapshot (`BEGIN DEFERRED`: the snapshot starts at the first statement). The read is in the registry of the reads
    /// that run for its whole life: a stop round of the WAL ceiling ends it, running or idle (`server_busy`), and so does
    /// `shutdown`. It ends at `UserRead::end`, at the drop of the handle, and at the end of `options.hold`
    /// (`read_expired`); then it rolls back and gives its reader back to the pool.
    ///
    /// Call it inside a Tokio runtime: the task is a blocking task of it.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a hold of 0 or above `HookLimits::read_hold_max`; `server_busy` after `shutdown` began;
    /// `storage` when no reader can be opened or no Tokio runtime runs.
    pub fn begin_user_read(
        self: &Arc<Database>,
        user: User,
        scope: SqlScope,
        options: crate::user_read::ReadOptions,
    ) -> Result<crate::user_read::UserRead, DbError> {
        let most = self.limits.read_hold_max;
        if options.hold.is_zero() || options.hold > most {
            return Err(DbError {
                code: "invalid_request",
                message: format!("the hold of a read must be 1 to {} ms", most.as_millis()),
                field: None,
                reason: None,
            });
        }
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| DbError::from(&QueryError::Internal("a read as a user needs a Tokio runtime".into())))?;
        let (tx, rx) = mpsc::sync_channel(crate::user_read::READ_QUEUE);
        let lease = self.lease_reader(tx.clone())?;
        // After the read is in the registry: `shutdown` sets `closing` before it ends the reads of the registry, so either
        // it ends this read or this check sees it.
        if self.lock_use().closing {
            return Err(crate::user_read::shut_down());
        }
        let hold_end = later(self.timer.now(), options.hold);
        let real_end = (!timer_is_held(self.timer.as_ref())).then(|| later(Instant::now(), options.hold));
        let task = crate::user_read::ReadTask {
            id: lease.entry,
            wal: wal_path(&self.dir).display().to_string(),
            schema: self.schema(),
            timer: self.timer.clone(),
            read_statement: self.limits.read_statement,
            user,
            scope,
            cap: options.cap_bytes,
            hold_end,
            real_end,
        };
        Ok(crate::user_read::UserRead::start(&runtime, task, lease, tx, rx))
    }

    /// Takes a reader for a read as a user and puts the read in the registry, with `on_stop` as its waker.
    fn lease_reader(self: &Arc<Database>, on_stop: SyncSender<crate::user_read::ReadMsg>) -> Result<ReaderLease, DbError> {
        let in_use = ReaderInUse::take(self.clone());
        let mut reader = self.take_reader().map_err(|error| DbError::from(&storage(chain_text(&error))))?;
        if let (Some(guard), false) = (self.guard.get(), reader.guarded) {
            crate::guard::install_chain(&reader.conn, Some(*guard), &reader.scope);
            reader.guarded = true;
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let entry = {
            let mut reads = lock_or_inner(&self.reads);
            let entry = reads.next;
            reads.next += 1;
            let mut running = RunningRead::new(reader.conn.get_interrupt_handle(), stopped.clone());
            running.user = true;
            running.on_stop = Some(on_stop);
            running.cancelled = cancelled.clone();
            reads.running.insert(entry, running);
            entry
        };
        Ok(ReaderLease { reader: Some(reader), entry, stopped, cancelled, in_use })
    }

    /// Waits until `shutdown` has begun (for a test).
    #[cfg(test)]
    fn wait_until_closing(&self) {
        let state = self.lock_use();
        let _state = self.use_changed.wait_while(state, |state| !state.closing).unwrap_or_else(std::sync::PoisonError::into_inner);
    }

    /// The collection's definition, or `UnknownCollection`.
    pub(crate) fn definition<'s>(schema: &'s Schema, collection: &CollectionName) -> Result<&'s Collection, QueryError> {
        schema.collections.get(collection).ok_or_else(|| QueryError::UnknownCollection(collection.clone()))
    }

    /// The source (what follows `FROM`, aliased [`ROW_ALIAS`]), the read rule and the filter as one
    /// condition over it, with the values of both in order, and the `ORDER BY` of `order` (the id order
    /// when it is empty); one code path for a pure rule and for a rule with `exists`. The filter is
    /// masked here (`Collection::query_sql`), so that no caller can let a filter see a hidden value: each
    /// field with a read rule that the filter or the order names is read from a derived table that holds
    /// the masked value, so the field's rule is in the SQL once. The caller checks the filter first.
    ///
    /// A query whose SQL would bind more than [`MAX_QUERY_PARAMS`] values is refused with
    /// `ExprError::FilterTooLarge`: `query_ids` binds at most [`ID_CHUNK`] ids more, and the total
    /// stays below SQLite's limit (32 766), so no legal filter gets a storage error.
    ///
    /// This is the one place where the read rule of a read goes in: every read of a client and of server
    /// code (`find_on`, `get_on`) gets its condition here. With [`Authority::Full`] the rule is `(1)` with no
    /// values and no field is masked; with [`Authority::User`] it is the read rule of that user. The public
    /// query functions that only the sync server calls take a `&User` and pass `Authority::User` (decision
    /// D4 of the plan of part 3a), so that their signatures and their about 75 call sites do not change.
    pub(crate) fn condition<'a>(
        schema: &Schema,
        definition: &'a Collection,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: CheckedOrder<'_>,
    ) -> Result<Condition<'a>, QueryError> {
        condition_in(schema, definition, authority, collection, filter, order)
    }

    /// `condition` for a client filter, in id order, after `Collection::check_filter`. With a window,
    /// the condition is the filter AND the window's range (`effective_filter`): the range is built here
    /// from the window's order and end, which `Collection::check_order` checks, and it does not go
    /// through `check_filter`, whose operator rules are for client filters.
    fn checked_condition<'s>(
        schema: &'s Schema,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: Option<&Window>,
    ) -> Result<Condition<'s>, QueryError> {
        let definition = Self::definition(schema, collection)?;
        if let Some(filter) = filter {
            definition.check_filter_for(filter, authority).map_err(QueryError::InvalidExpression)?;
        }
        let Some(window) = window else {
            return Self::condition(schema, definition, authority, collection, filter, CheckedOrder::ID);
        };
        definition.checked_order(&window.order, &window.extent(), authority).map_err(QueryError::InvalidOrder)?;
        let combined = effective_filter(filter, &window.order, &window.end);
        // The in-memory feed evaluates the same tree, and `Expr::eval` is false above the node limit.
        if combined.as_ref().is_some_and(|tree| tree.node_count() > MAX_NODES) {
            return Err(QueryError::InvalidExpression(ExprError::TooLarge));
        }
        Self::condition(schema, definition, authority, collection, combined.as_ref(), CheckedOrder::ID)
    }

    /// The rows of `collection` that the read rule lets `user` see and that match `filter`, with the
    /// sequence number that they include. Each row is projected for `user` (`Collection::project`): it
    /// lacks the fields that `user` may not read, and `filter` sees such a field as null. A filter that
    /// names a field that `user` can read in no row is refused. A collection without a read rule gives no rows. A read rule
    /// with `exists` reads the other collections in the same read transaction as the rows and `seq`.
    ///
    /// # Errors
    ///
    /// An unknown collection, a filter that `Collection::check_filter` refuses, more rows than the snapshot
    /// limit of [`Options::row_limits`] (`QueryError::TooManyRows`), or a SQLite failure.
    pub fn query(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>) -> Result<Snapshot, QueryError> {
        self.query_with(&Authority::User(user.clone()), collection, filter, None)
    }

    /// The rows of a live window (`Window`): `query` with the client's `filter` AND the range of the
    /// window's end value (`window_range` of its first term), in id order. For the change feed of an
    /// ordered subscription to a dependent collection, after its snapshot (`query_ordered`).
    ///
    /// The client's filter goes through `Collection::check_filter`, as in `query`. The range does not:
    /// the server builds it from the window, so its ordering operators are allowed on every orderable
    /// kind (also `bool`, `enum` and `relation`, where a client filter has `eq` and `ne` only). The
    /// window's order and end value go through `Collection::check_order` (an end value of a kind that
    /// the first term's field cannot hold is `invalid_order`). A field with a read rule is masked in the
    /// range as in the filter: a hidden value is null.
    ///
    /// # Errors
    ///
    /// As `query`; also an order or an end value that `check_order` refuses (`QueryError::InvalidOrder`),
    /// and a filter that with the range passes the node limit of a tree (`QueryError::InvalidExpression`).
    pub fn query_window(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: &Window,
    ) -> Result<Snapshot, QueryError> {
        self.query_with(&Authority::User(user.clone()), collection, filter, Some(window))
    }

    fn query_with(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: Option<&Window>,
    ) -> Result<Snapshot, QueryError> {
        let schema = self.schema();
        let condition = Self::checked_condition(&schema, authority, collection, filter, window)?;
        let dependent = schema.is_dependent(collection);
        let snapshot = self.with_reader(|conn| {
            // The first read of the transaction fixes its snapshot; the rows come from the same one.
            let seq = read_seq(conn)?;
            // One row more than the limit tells a full result from a result that is too large.
            let rows = select_rows(conn, collection, &condition, Some(self.rows.snapshot_rows.saturating_add(1)))?;
            Ok(Snapshot { rows: projected(condition.definition, authority, rows), seq })
        })?;
        let limit = self.rows.snapshot_rows;
        if snapshot.rows.len() > limit {
            tracing::debug!(collection = %collection, dependent, limit, "a query has too many rows");
            return Err(QueryError::TooManyRows { limit });
        }
        tracing::debug!(collection = %collection, dependent, rows = snapshot.rows.len(), seq = snapshot.seq, "query");
        Ok(snapshot)
    }

    /// The window of an ordered query (spec section 6): the rows of `query`, in the order of `order`
    /// (then `id`), from the start of the order through the window's end value of the first term, ties
    /// included. The end value is the first-term value of the `limit`-th row for [`Extent::Limit`] (an
    /// open window when fewer rows match), the given value for [`Extent::Until`], and none for
    /// [`Extent::All`]. A field with a read rule orders, and bounds the window, by its masked value: a
    /// hidden value is null. The end value, the rows and `seq` come from one read transaction.
    ///
    /// Two statements: the end value (`LIMIT 1 OFFSET limit - 1`, ordered by the first term), then the
    /// rows of the filter AND [`crate::window_range`] of the end value, in the order, at most
    /// the snapshot limit of [`Options::row_limits`] + 1 of them. The second reads the tie with the window: no
    /// second pass.
    ///
    /// # Errors
    ///
    /// An unknown collection; a filter that `Collection::check_filter` refuses, or, for a `Limit` or an
    /// `Until` (which can add a range; `All` never does), that with the range of a window would pass the
    /// node limit of a tree or the bound-value budget (`QueryError::InvalidExpression`); an order that `Collection::check_order` refuses
    /// (`QueryError::InvalidOrder`); more rows than the snapshot limit of [`Options::row_limits`]
    /// (`QueryError::TooManyRows`); or a
    /// SQLite failure.
    pub fn query_ordered(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: &[OrderTerm],
        extent: &Extent,
    ) -> Result<OrderedSnapshot, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let read = Self::ordered_read(&schema, authority, collection, filter, order, extent)?;
        let snapshot = self.with_reader(|conn| {
            // The first read of the transaction fixes its snapshot; both statements read the same one.
            let seq = read_seq(conn)?;
            let (rows, end) = self.read_window(conn, authority, collection, &read)?;
            Ok(OrderedSnapshot { rows, seq, end })
        })?;
        let dependent = schema.is_dependent(collection);
        let open = snapshot.end == WindowEnd::Open;
        let limit = self.rows.snapshot_rows;
        if snapshot.rows.len() > limit {
            tracing::debug!(collection = %collection, dependent, open, limit, "an ordered query has too many rows");
            return Err(QueryError::TooManyRows { limit });
        }
        tracing::debug!(collection = %collection, dependent, terms = order.len(), open, rows = snapshot.rows.len(), seq = snapshot.seq, "ordered query");
        Ok(snapshot)
    }

    /// The checks of `query_ordered`, before its read transaction.
    fn ordered_read<'a>(
        schema: &'a Schema,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&'a Expr>,
        order: &'a [OrderTerm],
        extent: &'a Extent,
    ) -> Result<OrderedRead<'a>, QueryError> {
        let definition = Self::definition(schema, collection)?;
        if let Some(filter) = filter {
            definition.check_filter_for(filter, authority).map_err(QueryError::InvalidExpression)?;
        }
        let order = definition.checked_order(order, extent, authority).map_err(QueryError::InvalidOrder)?;
        // A `Limit` or an `Until` can add a range to the filter; `All` never does. With a range, the
        // largest window filter (a range with a value) must stay within the node limit (an in-memory
        // evaluation of a larger tree is false), and its SQL within the bound-value budget.
        if !matches!(extent, Extent::All) {
            let widest = effective_filter(filter, order.terms(), &WindowEnd::Until(Scalar::Int(0)));
            if widest.as_ref().is_some_and(|tree| tree.node_count() > MAX_NODES) {
                return Err(QueryError::InvalidExpression(ExprError::TooLarge));
            }
            Self::condition(schema, definition, authority, collection, widest.as_ref(), order)?;
        }
        let base = Self::condition(schema, definition, authority, collection, filter, order)?;
        Ok(OrderedRead { schema, definition, filter, order, extent, base })
    }

    /// The rows of the window of `read` and its end, in the read transaction of `conn`: the end value,
    /// then at most the snapshot limit of [`Options::row_limits`] + 1 rows, projected for `authority`.
    fn read_window(
        &self,
        conn: &Connection,
        authority: &Authority,
        collection: &CollectionName,
        read: &OrderedRead<'_>,
    ) -> Result<(Vec<Row>, WindowEnd), QueryError> {
        let OrderedRead { schema, definition, filter, order, extent, base } = read;
        let end = match extent {
            Extent::All => WindowEnd::Open,
            Extent::Until(value) => WindowEnd::Until(value.clone()),
            Extent::Limit(limit) => end_value(conn, base, *order, *limit)?,
        };
        let window = effective_filter(*filter, order.terms(), &end);
        let condition = Self::condition(schema, definition, authority, collection, window.as_ref(), *order)?;
        let rows = select_rows(conn, collection, &condition, Some(self.rows.snapshot_rows.saturating_add(1)))?;
        Ok((projected(definition, authority, rows), end))
    }

    /// An aggregate of the rows of `collection` that the read rule lets `user` see and that match
    /// `filter` (spec section 8): the groups of `query`, in key order, with the sequence number that they
    /// include. The request goes through `Collection::check_aggregate` (no group field and no measure's
    /// field has a read rule) and the filter through `Collection::check_filter`; the filter sees a field
    /// that is hidden from `user` as null, as in `query`. The rows, the groups and `seq` come from one
    /// read transaction, and the read rule (also with `exists`) is in the same statement.
    ///
    /// One statement (`CheckedAggregate::statement`) with `LIMIT MAX_GROUPS + 1`: one group more than
    /// the limit tells a full result from one that is too large. The limit bounds the groups that come
    /// back, not the rows that are read: `GROUP BY ... ORDER BY` reads every row that the user may read
    /// and the filter keeps, on each call, with no row limit. Values follow
    /// spec section 8.4: an int `sum` outside ±`MAX_INT`, or SQLite's "integer overflow", is
    /// `QueryError::AggregateOverflow`, naming the first such measure in group order, then measure order
    /// (for SQLite's error, the first `sum` or `avg` of an int field, which can be another measure than
    /// the one whose running total left i64); a bool `min` or `max` is a bool; a zero `min` or `max` of
    /// a real is `0.0`.
    ///
    /// # Errors
    ///
    /// An unknown collection; a request that `check_aggregate` refuses (`QueryError::InvalidAggregate`);
    /// a filter that `check_filter` refuses or whose SQL passes the bound-value budget
    /// (`QueryError::InvalidExpression`); more than [`MAX_GROUPS`] groups (`QueryError::TooManyGroups`); groups over [`MAX_AGGREGATE_BYTES`] as JSON (`QueryError::AggregateTooLarge`);
    /// an int sum out of range (`QueryError::AggregateOverflow`); or a SQLite failure.
    pub fn query_aggregate(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        query: &AggregateQuery,
    ) -> Result<AggregateSnapshot, QueryError> {
        let authority = Authority::User(user.clone());
        let schema = self.schema();
        self.with_reader(|conn| aggregate_on(conn, &schema, &authority, collection, filter, query))
    }

    /// The rows among `ids` that the read rule lets `user` see and that match `filter`, with the
    /// sequence number that they include: `query` restricted to `ids`, for the change feed. An id
    /// that does not exist or that the user cannot see gives no row; an id given twice gives its row
    /// once. The rows are projected and the filter masked as in `query`. The ids are bound in statements of at most 500, all in one read transaction; an empty
    /// list gives no rows and the current sequence number. There is no row limit: `ids` bounds the result.
    ///
    /// # Errors
    ///
    /// An unknown collection, a filter that `Collection::check_filter` refuses, or a SQLite failure.
    pub fn query_ids(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        ids: &[RowId],
    ) -> Result<Snapshot, QueryError> {
        self.query_ids_with(&Authority::User(user.clone()), collection, filter, None, ids)
    }

    /// `query_ids` for a live window: the rows among `ids` that `query_window` with the same arguments
    /// gives. The client's filter and the window are checked as in `query_window`.
    ///
    /// # Errors
    ///
    /// As `query_window`, except that there is no row limit.
    pub fn query_window_ids(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: &Window,
        ids: &[RowId],
    ) -> Result<Snapshot, QueryError> {
        self.query_ids_with(&Authority::User(user.clone()), collection, filter, Some(window), ids)
    }

    fn query_ids_with(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: Option<&Window>,
        ids: &[RowId],
    ) -> Result<Snapshot, QueryError> {
        let schema = self.schema();
        let condition = Self::checked_condition(&schema, authority, collection, filter, window)?;
        // Sorted by bytes, as the rows are: the chunks' rows then follow each other in id order.
        let unique: Vec<&RowId> = ids.iter().collect::<BTreeSet<_>>().into_iter().collect();
        let snapshot = self.with_reader(|conn| {
            // The first read of the transaction fixes its snapshot; every chunk reads the same one.
            let seq = read_seq(conn)?;
            let rows = rows_by_ids(conn, collection, &condition, authority, &unique, |_| Ok(()))?;
            Ok(Snapshot { rows, seq })
        })?;
        let dependent = schema.is_dependent(collection);
        tracing::debug!(collection = %collection, dependent, ids = unique.len(), rows = snapshot.rows.len(), seq = snapshot.seq, "id query");
        Ok(snapshot)
    }

    /// The root rows (as `query`, or `query_ordered` when `order` is given) and every node of `plan` that
    /// is not left out, in one read transaction (spec sections 6.4 and 10.4).
    ///
    /// In the transaction: `seq`, the root rows, then the nodes of the root rows as `expand_rows` reads them,
    /// with the bounds of `limits` ([`ExpandLimits::default`] has those of the spec). A node of a dependent
    /// collection, a node of more than `limits.node_rows` rows, and a node that would make the node rows pass
    /// `limits.bytes` are left out, with every node under them; that is never an error.
    ///
    /// # Errors
    ///
    /// The checks and errors of `query` (no `order`) or of `query_ordered` (with an `order`) for the root,
    /// also more root rows than the snapshot limit of [`Options::row_limits`] (`QueryError::TooManyRows`); a
    /// plan whose nodes do
    /// not fit the schema and `collection` (`QueryError::InvalidExpand`); or a SQLite failure.
    pub fn query_expanded(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        order: Option<(&[OrderTerm], &Extent)>,
        plan: &ExpandPlan,
        limits: ExpandLimits,
    ) -> Result<ExpandedSnapshot, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let root = match order {
            None => RootRead::Plain(Self::checked_condition(&schema, authority, collection, filter, None)?),
            Some((terms, extent)) => RootRead::Ordered(Self::ordered_read(&schema, authority, collection, filter, terms, extent)?),
        };
        let expander = expander_in(&schema, authority, collection, plan, None, limits, &[])?;
        let answer = self.with_reader(|conn| {
            // The first read of the transaction fixes its snapshot; the root and every node read the same one.
            let seq = read_seq(conn)?;
            let (rows, end) = match &root {
                RootRead::Plain(condition) => (limited_rows(conn, collection, condition, authority, self.rows.snapshot_rows)?, None),
                RootRead::Ordered(read) => {
                    let (rows, end) = self.read_window(conn, authority, collection, read)?;
                    if rows.len() > self.rows.snapshot_rows {
                        return Err(QueryError::TooManyRows { limit: self.rows.snapshot_rows });
                    }
                    (rows, Some(end))
                }
            };
            let nodes = expander.read(conn, authority, &rows)?;
            Ok(ExpandedSnapshot { rows, end, nodes, seq })
        });
        let dependent = schema.is_dependent(collection);
        match &answer {
            Ok(answer) => {
                let (node_rows, capped) = node_counts(&answer.nodes);
                let left_out = plan.nodes.len() - answer.nodes.len();
                tracing::debug!(collection = %collection, dependent, nodes = plan.nodes.len(), left_out, rows = answer.rows.len(), node_rows, capped, seq = answer.seq, "expanded query");
            }
            Err(error) => {
                tracing::debug!(collection = %collection, dependent, nodes = plan.nodes.len(), code = error.code(), "an expanded query is refused");
            }
        }
        answer
    }

    /// The nodes of `plan` for the given rows of `collection` (the plan's root), in their own read
    /// transaction: the prefetch of a `change` (spec section 10.3). `rows` are rows that `user` may read,
    /// as a query gave them; they are not read again. `only`, when given, names forward link fields of the
    /// root: the answer then holds only the nodes under those fields (an `update` that changed them).
    ///
    /// Each node's rows pass the read rule of the node's own collection for `user` and are projected with
    /// its field read rules, by the same condition as `query`: a row that `user` may not read is not in the
    /// answer, gives no link value to a deeper node, and never counts toward a cap. A node's rows are in id
    /// order; a row can be in more than one node. The keys and the parents are bound in chunks of 500.
    ///
    /// The left-out rule (spec section 10.4): a node of a dependent collection, a node of more than
    /// `limits.node_rows` rows, and a node that would make the node rows pass `limits.bytes` as JSON are
    /// left out, with every node under them. A node that is left out has no entry; it is never an error.
    /// The bytes of `rows` do not count.
    ///
    /// # Errors
    ///
    /// A plan whose nodes do not fit the schema and `collection` (`QueryError::InvalidExpand`, or
    /// `QueryError::Internal` for a parent after its node); or a SQLite failure.
    pub fn expand_rows(
        &self,
        user: &User,
        collection: &CollectionName,
        rows: &[Row],
        plan: &ExpandPlan,
        only: Option<&BTreeSet<String>>,
        limits: ExpandLimits,
    ) -> Result<Vec<NodeRows>, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let expander = expander_in(&schema, authority, collection, plan, only, limits, &[])?;
        let nodes = self.with_reader(|conn| expander.read(conn, authority, rows))?;
        let (node_rows, capped) = node_counts(&nodes);
        tracing::debug!(collection = %collection, rows = rows.len(), nodes = nodes.len(), left_out = plan.nodes.len() - nodes.len(), node_rows, capped, "expanded rows");
        Ok(nodes)
    }

    /// The condition of a key read (spec section 9.1): the read rule of the key's collection AND
    /// `r."<field>" IN (SELECT value FROM json_each(?))`, with `values` bound as one JSON array, in id
    /// order. The key is checked again against the schema of the read, so the field in the SQL text is
    /// a name of it.
    fn key_condition<'s>(schema: &'s Schema, authority: &Authority, key: &KeyField, values: &[RowId]) -> Result<Condition<'s>, QueryError> {
        let key = schema.key_field(key.collection(), key.field()).map_err(QueryError::InvalidKey)?;
        let definition = Self::definition(schema, key.collection())?;
        let mut condition = Self::condition(schema, definition, authority, key.collection(), None, CheckedOrder::ID)?;
        // The field is a name of the schema (`key_field`), so it is safe as a quoted identifier.
        condition.sql = format!("({}) AND ({ROW_ALIAS}.\"{}\" IN (SELECT value FROM json_each(?)))", condition.sql, key.field());
        let list = serde_json::to_string(values).map_err(|error| QueryError::Internal(format!("a key list as JSON: {error}")))?;
        condition.params.push(Scalar::Text(list));
        Ok(condition)
    }

    /// The rows of a key subscription (spec section 9): the rows of the key's collection that `user` may
    /// read and whose key field is one of `values`, projected for `user` as in `query`, in id order, with
    /// the sequence number that they include. A value given twice counts once; an empty list gives no
    /// rows. The values are bound as one JSON value, whatever their text. A read rule with `exists` reads
    /// the other collections in the same read transaction.
    ///
    /// # Errors
    ///
    /// A key that does not pass `Schema::key_field` for this database's schema (`QueryError::InvalidKey`),
    /// more rows than the snapshot limit of [`Options::row_limits`] (`QueryError::TooManyRows`), or a SQLite
    /// failure.
    pub fn query_keys(&self, user: &User, key: &KeyField, values: &[RowId]) -> Result<Snapshot, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let condition = Self::key_condition(&schema, authority, key, values)?;
        let snapshot = self.with_reader(|conn| {
            let seq = read_seq(conn)?;
            Ok(Snapshot { rows: limited_rows(conn, key.collection(), &condition, authority, self.rows.snapshot_rows)?, seq })
        });
        log_keys(key, values, snapshot.as_ref().map(|snapshot| (snapshot.rows.len(), snapshot.seq)));
        snapshot
    }

    /// `query_keys` and the nodes of `plan` for its rows, in one read transaction: the answer of a key
    /// subscription with paths (a `snapshot` or a `keyed`, spec section 10.3). The nodes are read as
    /// `expand_rows` reads them, with the left-out rule. `end` is `None`.
    ///
    /// # Errors
    ///
    /// As `query_keys`; also a plan whose nodes do not fit the schema and the key's collection
    /// (`QueryError::InvalidExpand`).
    pub fn query_keys_expanded(
        &self,
        user: &User,
        key: &KeyField,
        values: &[RowId],
        plan: &ExpandPlan,
        limits: ExpandLimits,
    ) -> Result<ExpandedSnapshot, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let condition = Self::key_condition(&schema, authority, key, values)?;
        let expander = expander_in(&schema, authority, key.collection(), plan, None, limits, &[])?;
        let answer = self.with_reader(|conn| {
            let seq = read_seq(conn)?;
            let rows = limited_rows(conn, key.collection(), &condition, authority, self.rows.snapshot_rows)?;
            let nodes = expander.read(conn, authority, &rows)?;
            Ok(ExpandedSnapshot { rows, end: None, nodes, seq })
        });
        log_keys(key, values, answer.as_ref().map(|answer| (answer.rows.len(), answer.seq)));
        answer
    }

    /// What changed for a subscription (the client's `filter`, no window) after `since` (spec section 8):
    /// a [`Delta`], or the reason why there is none ([`Resume::Refused`]). It is always computed for
    /// `user` and the rules of now; `since` is a claim of the client and only bounds what is read.
    ///
    /// In one read transaction: the current sequence number S, the horizon H, the rows whose `_seq` is
    /// above `since` (each with whether it matches now), and the tombstones of the collection above
    /// `since`. The refusals: `since < H` ([`ResumeRefusal::BelowHorizon`]), `since > S`
    /// ([`ResumeRefusal::AboveSeq`]), a read rule with `exists` ([`ResumeRefusal::Dependent`]), and more
    /// changed rows and tombstones together than the delta limit of [`Options::row_limits`]
    /// ([`ResumeRefusal::TooLarge`]; a
    /// tombstone of an id that is also a changed row counts too).
    ///
    /// # Errors
    ///
    /// As `query`: an unknown collection, a filter that `Collection::check_filter` refuses, or a SQLite failure.
    pub fn query_delta(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, since: u64) -> Result<Resume, QueryError> {
        self.query_delta_with(&Authority::User(user.clone()), collection, filter, None, since)
    }

    /// `query_delta` for a live window: the client's `filter` AND the range of the window's end value, as
    /// `query_window` reads them. A row that left the range after `since` is a delete; a row that entered
    /// it is a row.
    ///
    /// # Errors
    ///
    /// As `query_window`, except that there is no row limit (the entry limit is a refusal).
    pub fn query_window_delta(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: &Window,
        since: u64,
    ) -> Result<Resume, QueryError> {
        self.query_delta_with(&Authority::User(user.clone()), collection, filter, Some(window), since)
    }

    fn query_delta_with(
        &self,
        authority: &Authority,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: Option<&Window>,
        since: u64,
    ) -> Result<Resume, QueryError> {
        let schema = self.schema();
        let condition = Self::checked_condition(&schema, authority, collection, filter, window)?;
        self.delta(&schema, authority, collection, &condition, since, None)
    }

    /// `query_delta` (no `window`) or `query_window_delta` (with a `window`), and the nodes of `plan` for
    /// the delta's `rows`, in the delta's read transaction ([`Delta::nodes`]): a `delta` with `expanded`
    /// (spec section 10.3). The nodes are read as `expand_rows` reads them, with the left-out rule; the
    /// `deletes` get none. A refused delta reads no node.
    ///
    /// `expand` is the plan and its bounds, as `expand_rows` takes them.
    ///
    /// # Errors
    ///
    /// As `query_delta` or `query_window_delta`; also a plan whose nodes do not fit the schema and
    /// `collection` (`QueryError::InvalidExpand`).
    pub fn query_delta_expanded(
        &self,
        user: &User,
        collection: &CollectionName,
        filter: Option<&Expr>,
        window: Option<&Window>,
        since: u64,
        (plan, limits): (&ExpandPlan, ExpandLimits),
    ) -> Result<Resume, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let condition = Self::checked_condition(&schema, authority, collection, filter, window)?;
        let expander = expander_in(&schema, authority, collection, plan, None, limits, &[])?;
        self.delta(&schema, authority, collection, &condition, since, Some(&expander))
    }

    /// What changed for a key subscription after `since` (spec sections 9.4 and 12): 2a's two statements
    /// (`query_delta`) with "the key field is one of `values`" as the filter. A row that changed after
    /// `since` and is in the set now is a row; a row that changed and is not in the set (it left the set,
    /// the user may not read it, or it was never in the set) and a tombstone of the collection are deletes.
    /// So a changed row outside the set comes back as a delete id and counts toward
    /// the delta limit of [`Options::row_limits`] (spec section 20).
    ///
    /// # Errors
    ///
    /// A key that does not pass `Schema::key_field` for this database's schema (`QueryError::InvalidKey`),
    /// or a SQLite failure. The refusals of `query_delta` (also [`ResumeRefusal::Dependent`]) are a
    /// [`Resume::Refused`].
    pub fn query_keys_delta(&self, user: &User, key: &KeyField, values: &[RowId], since: u64) -> Result<Resume, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let condition = Self::key_condition(&schema, authority, key, values)?;
        self.delta(&schema, authority, key.collection(), &condition, since, None)
    }

    /// `query_keys_delta` and the nodes of `plan` for the delta's `rows`, in one read transaction
    /// ([`Delta::nodes`]), as `query_delta_expanded`.
    ///
    /// # Errors
    ///
    /// As `query_keys_delta`; also a plan whose nodes do not fit the schema and the key's collection
    /// (`QueryError::InvalidExpand`).
    pub fn query_keys_delta_expanded(
        &self,
        user: &User,
        key: &KeyField,
        values: &[RowId],
        since: u64,
        plan: &ExpandPlan,
        limits: ExpandLimits,
    ) -> Result<Resume, QueryError> {
        let authority = &Authority::User(user.clone());
        let schema = self.schema();
        let condition = Self::key_condition(&schema, authority, key, values)?;
        let expander = expander_in(&schema, authority, key.collection(), plan, None, limits, &[])?;
        self.delta(&schema, authority, key.collection(), &condition, since, Some(&expander))
    }

    /// The delta of `condition` over `collection` after `since`, and the nodes of its rows when an
    /// expander is given: the body of every delta read. `schema` is the schema that the caller took for the read.
    fn delta(
        &self,
        schema: &Schema,
        authority: &Authority,
        collection: &CollectionName,
        condition: &Condition<'_>,
        since: u64,
        expander: Option<&Expander<'_>>,
    ) -> Result<Resume, QueryError> {
        if schema.is_dependent(collection) {
            tracing::debug!(collection = %collection, since, reason = ResumeRefusal::Dependent.reason(), "no delta");
            return Ok(Resume::Refused(ResumeRefusal::Dependent));
        }
        let resume = self.with_reader(|conn| {
            // The first read of the transaction fixes its snapshot: S, H, the rows and the tombstones come from it.
            let seq = read_seq(conn)?;
            let horizon = read_meta(conn, "horizon").map_err(storage)?;
            if since < horizon {
                return Ok(Resume::Refused(ResumeRefusal::BelowHorizon));
            }
            if since > seq {
                return Ok(Resume::Refused(ResumeRefusal::AboveSeq));
            }
            // One entry more than the limit tells a full delta from one that is too large.
            let limit = self.rows.delta_entries;
            let (rows, other) = changed_rows(conn, collection, condition, since, limit.saturating_add(1))?;
            let changed = rows.len() + other.len();
            if changed > limit {
                return Ok(Resume::Refused(ResumeRefusal::TooLarge));
            }
            // `changed` is at most `limit` here, so the difference is at least 1.
            let tombstones = tombstones_after(conn, collection, since, limit.saturating_add(1) - changed)?;
            if changed + tombstones.len() > limit {
                return Ok(Resume::Refused(ResumeRefusal::TooLarge));
            }
            let rows = projected(condition.definition, authority, rows);
            // The row decides: an id that is sent as a row is not a delete (a row deleted and made again).
            let kept: BTreeSet<&str> = rows.iter().filter_map(row_id).collect();
            let deletes: BTreeSet<RowId> = other.into_iter().chain(tombstones).filter(|id| !kept.contains(id.as_str())).collect();
            let nodes = match expander {
                Some(expander) => expander.read(conn, authority, &rows)?,
                None => Vec::new(),
            };
            Ok(Resume::Delta(Delta { rows, deletes: deletes.into_iter().collect(), seq, nodes }))
        })?;
        match &resume {
            Resume::Delta(delta) => {
                tracing::debug!(collection = %collection, since, seq = delta.seq, rows = delta.rows.len(), deletes = delta.deletes.len(), nodes = delta.nodes.len(), "delta");
            }
            Resume::Refused(refusal) => tracing::debug!(collection = %collection, since, reason = refusal.reason(), "no delta"),
        }
        Ok(resume)
    }

    /// Applies the operations in one transaction and returns the commit's sequence number.
    /// Blocks until the writer thread answers; `on_commit` has run by then. An empty batch, and a batch
    /// whose changes cancel out (`has_net_change`), makes no commit and returns the current sequence number.
    ///
    /// # Errors
    ///
    /// The first operation that fails ends the batch, and nothing of it is stored. `WriteError::code`
    /// gives the code for the client.
    pub fn write(&self, user: &User, ops: Vec<Op>) -> Result<u64, WriteError> {
        self.send_write(Authority::User(user.clone()), plain_origin(Some(user)), ops, None, None, false).map(|written| written.seq)
    }

    /// [`Database::write`] for `authority`: with [`Authority::User`] it is the write of that user; with
    /// [`Authority::Full`] (server code) no row rule and no field write rule runs, and every validation step,
    /// the hooks, the constraints of the table and the commit (its number, `_seq`, tombstones, `on_commit`)
    /// are as for a user. It has no write key: server code has none (spec section 10.4).
    ///
    /// # Errors
    ///
    /// As [`Database::write`].
    pub fn write_as(&self, authority: &Authority, ops: Vec<Op>) -> Result<u64, WriteError> {
        self.send_write(authority.clone(), plain_origin(authority.user()), ops, None, None, false).map(|written| written.seq)
    }

    /// A write with an origin, an optional write key and an optional hook session (spec section 8.4, step 3).
    /// The session runs the `before` hooks of each op inside the transaction, in registration order; the guards
    /// of a client batch ran before (`ServerCode::guard`). The session ends when the batch ends. With no session
    /// the batch runs as [`Database::write_as`] does. A key needs [`Authority::User`]: a key is scoped to a user.
    ///
    /// A refusal that is a decision about the ops is stored with the key, also `rejected` (with its `reason`
    /// and `field`) and `rule_denied` of a hook; a repeat gets it again and runs no hook. `server_error`,
    /// `hook_timeout` and `server_busy` are not stored: a later write with the same key runs again. The client sends
    /// it again only after `server_busy`.
    ///
    /// # Errors
    ///
    /// As [`Database::write_keyed`], and the errors of the hooks: `rejected`, `rule_denied`, `server_error`,
    /// `hook_timeout`. Each error leaves the database, the sequence number and the commits as they were.
    pub fn write_keyed_with(
        &self,
        authority: &Authority,
        origin: Origin,
        key: Option<&WriteKey>,
        ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>,
    ) -> Result<Written, WriteError> {
        self.write_keyed_marked_with(authority, origin, key, ops, session, None)
    }

    /// A record write (as [`Database::write_keyed_with`] with no key) where `expect[i]` is the `_version` that the caller
    /// read for the update or delete at `i`. `expect` is empty (no check) or has one item for each op; an insert has `None`
    /// (an insert with a version is `invalid_row`).
    /// `decided` holds the generation of the server code whose session and guards the caller used (`ServerCode::pinned`),
    /// as the hub gives it: when the writer's generation is another one, the write is refused as `server_busy` and
    /// nothing is written (`None`: no check). It also holds the rows that the guards read ([`crate::Decided::read`]): when
    /// one changed, the write is refused as `write_conflict` before its first op, and nothing is written.
    ///
    /// # Errors
    ///
    /// As [`Database::write_keyed_with`], and `write_conflict`.
    pub fn write_checked(
        &self,
        authority: &Authority,
        origin: Origin,
        ops: Vec<Op>,
        expect: Vec<Option<i64>>,
        session: Option<Box<dyn HookSession>>,
        decided: crate::Decided,
    ) -> Result<Written, WriteError> {
        self.write_checked_job(authority, origin, (ops, expect), session, decided, None)
    }

    /// [`Database::write_checked`] with `also`, which runs on the same transaction after the ops and the `beforeCommit`
    /// hooks, before the commit: its statements commit with the ops or not at all. An error of `also` rolls the whole
    /// batch back and is the error of the write. `also` itself has no scope and no rule: it runs as the writer, so each
    /// caller must give it a scope (a Rust package: `PackageDb::scoped`, which holds it to the package's private tables).
    /// When only `also` changed a table (the ops had no net change), the transaction commits with no new number.
    ///
    /// The step stays in `also` when the writer refuses the write before its ops (`write_conflict`, `server_busy`), so a
    /// retry gives the same `also` again; it runs at most one time.
    ///
    /// # Errors
    ///
    /// As [`Database::write_checked`], and the error of `also`.
    pub fn write_checked_also<T: Send + 'static>(
        &self,
        authority: &Authority,
        origin: Origin,
        (ops, expect): (Vec<Op>, Vec<Option<i64>>),
        (session, decided): (Option<Box<dyn HookSession>>, crate::Decided),
        also: &WriteAlso<T>,
    ) -> Result<(Written, T), WriteError> {
        let written = self.write_checked_job(authority, origin, (ops, expect), session, decided, Some(also.job.clone()))?;
        // The step sends its value before the writer answers; a write whose step did not run has no value.
        let value = also.value.try_recv().map_err(|_| WriteError::Storage("the write gave no value of its also step".into()))?;
        Ok((written, value))
    }

    /// The path of [`Database::write_checked`] and [`Database::write_checked_also`].
    fn write_checked_job(
        &self,
        authority: &Authority,
        origin: Origin,
        (ops, expect): (Vec<Op>, Vec<Option<i64>>),
        session: Option<Box<dyn HookSession>>,
        decided: crate::Decided,
        also: Option<AlsoSlot>,
    ) -> Result<Written, WriteError> {
        if !expect.is_empty() && expect.len() != ops.len() {
            // An empty batch has no collection to name; the core `writes` name stands for the batch itself.
            let collection = match ops.first() {
                Some(Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. }) => collection.clone(),
                None => {
                    CollectionName::new(&PackageName::builtin(), "writes").map_err(|error| WriteError::ServerError(error.to_string()))?
                }
            };
            return Err(WriteError::InvalidRow {
                collection,
                message: format!("{} expected versions for {} ops", expect.len(), ops.len()),
                field: None,
            });
        }
        // An insert has no row to compare, so a version for it is a fault of the caller, not a check to skip.
        let versioned_insert = ops.iter().zip(&expect).find_map(|(op, want)| match (op, want) {
            (Op::Insert { collection, .. }, Some(_)) => Some(collection.clone()),
            _ => None,
        });
        if let Some(collection) = versioned_insert {
            return Err(WriteError::InvalidRow { collection, message: String::from("an insert has no expected version"), field: None });
        }
        let authority = authority.clone();
        let answer = self.enqueue(|reply| WriteCommand {
            authority,
            origin,
            ops,
            key: None,
            session,
            records: true,
            claim: None,
            mark: None,
            decided: decided.generation,
            read: decided.read,
            expect,
            also,
            events: Vec::new(),
            seat: crate::seat::SeatSlot::Absent,
            span: crate::TraceContext::capture(),
            reply,
        })?;
        answer.recv().map_err(|_| writer_gone())?
    }

    /// [`Database::write_keyed_with`] with the `mark` of a write of an impersonation session (part 1c spec 21): the
    /// commit also writes one row of the auth guard's marks table in its transaction, in the auth scope: the commit's
    /// number, the session, the actor and the target. The writes of the `before` and `beforeCommit` hooks of the batch
    /// are in the same commit, so the row marks them too. A replay of a stored key makes no commit and no row. A write
    /// of an impersonation session needs its mark, and only such a write may have one; a mark needs the guard, and its
    /// `user` must be the user of the batch: else the batch is refused with `storage`, and nothing is stored.
    ///
    /// # Errors
    ///
    /// As [`Database::write_keyed_with`].
    pub fn write_keyed_marked_with(
        &self,
        authority: &Authority,
        origin: Origin,
        key: Option<&WriteKey>,
        ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>,
        mark: Option<CommitMark>,
    ) -> Result<Written, WriteError> {
        self.write_keyed_marked_stamped(authority, origin, key, ops, session, mark, crate::Decided::default())
    }

    /// The number of the generation of the writer: 0 at the open, one more at each [`Database::operation`] that installed
    /// its next generation. The sync hub reads it with the server code whose guards it runs (I1 of the review of Task 12
    /// of plan 4c).
    #[must_use]
    pub fn write_generation(&self) -> u64 {
        self.served.stamp.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// [`Database::write_keyed_marked_with`] for a write whose guards the sync hub decided under the generation `decided`
    /// of the writer ([`Database::write_generation`]). When the writer reaches the write and its generation is another one
    /// (an operation installed a new schema and new server code since the decision), the write is refused with
    /// `server_busy`: it is not run and not stored under its key, and the client sends it again under the new generation.
    /// With no generation there is no check. When a row that the guards read changed ([`crate::Decided::read`]), the write
    /// is refused with `write_conflict` after the key lookup and before its first op, and it is not stored under its key.
    ///
    /// # Errors
    ///
    /// As [`Database::write_keyed_with`], `server_busy` for a write decided under another generation, and
    /// `write_conflict`.
    #[expect(clippy::too_many_arguments, reason = "the arguments of `write_keyed_marked_with` and the decision of the guards")]
    pub fn write_keyed_marked_stamped(
        &self,
        authority: &Authority,
        origin: Origin,
        key: Option<&WriteKey>,
        ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>,
        mark: Option<CommitMark>,
        decided: crate::Decided,
    ) -> Result<Written, WriteError> {
        // A caller's defect: server code has no write key (spec section 10.4). A release build refuses the write.
        debug_assert!(key.is_none() || authority.user().is_some(), "write_keyed_with: a write key needs Authority::User");
        let keyed = match (key, authority) {
            (None, _) => None,
            (Some(key), Authority::User(user)) => {
                Some(Keyed { user: user.clone(), key: key.clone(), hash: payload_hash(&ops), replace: None })
            }
            (Some(_), Authority::Full) => return Err(WriteError::ServerError("a write key needs a user: it is scoped to one".into())),
        };
        // The commit's origin carries the mark: its hooks, its `after` runs and its jobs take it from there (ruling 3 of
        // the merge of 3a into 1c).
        let origin = match &mark {
            Some(mark) => Origin { mark: Some(mark.clone()), ..origin },
            None => origin,
        };
        let answer = self.enqueue_decided(authority.clone(), origin, ops, keyed, session, (true, mark, decided))?;
        answer.recv().map_err(|_| writer_gone())?
    }

    fn send_write(
        &self,
        authority: Authority,
        origin: Origin,
        ops: Vec<Op>,
        key: Option<Keyed>,
        session: Option<Box<dyn HookSession>>,
        records: bool,
    ) -> Result<Written, WriteError> {
        let answer = self.enqueue_write(authority, origin, ops, key, session, (records, None))?;
        answer.recv().map_err(|_| writer_gone())?
    }

    /// A record write of server code outside a transaction (spec section 8.4), as [`Database::write_keyed_with`] with
    /// no key, for a caller that can end while its write waits in the writer's queue. When the caller gives `claim` up
    /// before the writer reaches the command, the write does not run (no hook, no row, no commit) and the session ends
    /// there; the answer is then `server_error`, which the caller that has gone does not read. When the writer reaches
    /// it first, the write runs, and the caller's end waits for its answer (`WriteClaim`). A job whose call ended at its
    /// limit runs again later (spec section 8.9), so a write that committed after the end would be stored two times.
    /// With `records` false the answer has no record (`db.batch`, and `{ record: false }`).
    /// `decided` is as for [`Database::write_checked`]: a write of a user whose guarded row changed is `write_conflict`.
    ///
    /// # Errors
    ///
    /// As [`Database::write_keyed_with`], `server_error` for a caller that had gone, and `write_conflict`.
    pub fn write_unless_gone(
        &self,
        authority: &Authority,
        origin: Origin,
        ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>,
        records: bool,
        (claim, decided): (Arc<WriteClaim>, crate::Decided),
    ) -> Result<Written, WriteError> {
        let authority = authority.clone();
        let answer = self.enqueue(|reply| WriteCommand {
            authority,
            origin,
            ops,
            key: None,
            session,
            records,
            claim: Some(claim),
            mark: None,
            decided: decided.generation,
            read: decided.read,
            expect: Vec::new(),
            also: None,
            events: Vec::new(),
            seat: crate::seat::SeatSlot::Absent,
            span: crate::TraceContext::capture(),
            reply,
        })?;
        answer.recv().map_err(|_| writer_gone())?
    }

    /// Writes `events` of a package as one commit of their own (design `docs/specs/2026-12-22-audit-core-design.md`,
    /// section 12): one audit row with `op = 'event'` for each, with the number, the time and the actor of the commit.
    /// The actor comes from `origin` as for a record write (`AuditActor::of`): the named actor of `Origin::actor`, which
    /// the commit checks against `users`, else the caller, else the kind of the origin. A commit with only events is a
    /// commit (no op, no `beforeCommit` hook). The writer checks the collection of each event against its schema, and
    /// refuses more than [`crate::audit::MAX_AUDIT_EVENTS`]. With `claim`, a caller that ends before the writer reaches
    /// the command writes nothing, as for [`Database::write_unless_gone`]. The mark of `origin` (an impersonation write
    /// that caused this one) is written with the commit.
    ///
    /// # Errors
    ///
    /// `audit_event` for a refused event, `unknown_actor` for a named actor that is not an enabled, not-deleted user,
    /// `read_only`, `server_busy` when the writer has stopped, `server_error` for a caller that had gone, `storage`.
    pub fn write_events(
        &self,
        origin: Origin,
        events: Vec<crate::audit::AuditEvent>,
        claim: Option<Arc<WriteClaim>>,
    ) -> Result<u64, WriteError> {
        let answer = self.enqueue(|reply| WriteCommand {
            authority: Authority::Full,
            origin,
            ops: Vec::new(),
            key: None,
            session: None,
            records: false,
            claim,
            mark: None,
            decided: None,
            read: Vec::new(),
            expect: Vec::new(),
            also: None,
            events,
            seat: crate::seat::SeatSlot::Absent,
            span: crate::TraceContext::capture(),
            reply,
        })?;
        answer.recv().map_err(|_| writer_gone())?.map(|written| written.seq)
    }

    /// [`Database::write_events`] for a job run, with the key `key` of the run (plan 2, Task 2B; spec 11.4), as a record
    /// write of the run has: a key that is stored gives its stored number and writes nothing, so that a run again of the
    /// job does not write its events twice. Else the events commit and the key is stored with the commit.
    ///
    /// # Errors
    ///
    /// As [`Database::write_events`], `KeyReused` when the order number is stored with another write (the job run takes
    /// it as a divergence), and a stored refusal as [`WriteError::Stored`].
    pub fn write_job_events(
        &self,
        origin: Origin,
        events: Vec<crate::audit::AuditEvent>,
        key: &JobWriteKey,
        claim: Arc<WriteClaim>,
    ) -> Result<u64, WriteError> {
        let keyed = Keyed::job_events(key, &events);
        let answer = self.enqueue(|reply| WriteCommand {
            authority: Authority::Full,
            origin,
            ops: Vec::new(),
            key: Some(keyed),
            session: None,
            records: false,
            claim: Some(claim),
            mark: None,
            decided: None,
            read: Vec::new(),
            expect: Vec::new(),
            also: None,
            events,
            seat: crate::seat::SeatSlot::Absent,
            span: crate::TraceContext::capture(),
            reply,
        })?;
        answer.recv().map_err(|_| writer_gone())?.map(|written| written.seq)
    }

    /// [`Database::write_unless_gone`] for the write of a user that a Rust function makes: the commit has the impersonation
    /// `mark` of the session, and `decided` holds the generation of the writer under which the guards of the write were
    /// decided (`ServerCode::pinned`) and the rows that they read.
    ///
    /// # Errors
    ///
    /// As [`Database::write_unless_gone`], and `server_busy` for a write decided under another generation.
    pub fn write_unless_gone_marked(
        &self,
        authority: &Authority,
        origin: Origin,
        ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>,
        (claim, mark, decided): (Arc<WriteClaim>, Option<CommitMark>, crate::Decided),
    ) -> Result<Written, WriteError> {
        let origin = match &mark {
            Some(mark) => Origin { mark: Some(mark.clone()), ..origin },
            None => origin,
        };
        let authority = authority.clone();
        let answer = self.enqueue(|reply| WriteCommand {
            authority,
            origin,
            ops,
            key: None,
            session,
            records: true,
            claim: Some(claim),
            mark,
            decided: decided.generation,
            read: decided.read,
            expect: Vec::new(),
            also: None,
            events: Vec::new(),
            seat: crate::seat::SeatSlot::Absent,
            span: crate::TraceContext::capture(),
            reply,
        })?;
        answer.recv().map_err(|_| writer_gone())?
    }

    /// [`Database::write_unless_gone`] with the key of a job write (plan 2, Task 2B; spec 11.4): a key that is stored
    /// gives its stored answer, as a client key does, and runs no hook and no commit; the answer then has the record of
    /// each insert and update as it was at the commit, so that a run again of the job gets what the first run got. Else
    /// the write runs and its key, with its answer, is stored with its commit. A decided refusal is stored with the key.
    /// An order number is checked by the authority and the ops of the write; an own key by the key only. With `records`
    /// false the key stores no record, and a stored key gives none.
    ///
    /// # Errors
    ///
    /// As [`Database::write_unless_gone`], `KeyReused` when the order number is stored with another write (the job run
    /// takes it as a divergence), and a stored refusal as [`WriteError::Stored`]. A `write_conflict` is not stored with
    /// the key.
    #[expect(clippy::too_many_arguments, reason = "the arguments of `write_unless_gone` and the key of the job write")]
    pub fn write_job_unless_gone(
        &self,
        authority: &Authority,
        origin: Origin,
        key: &JobWriteKey,
        ops: Vec<Op>,
        session: Option<Box<dyn HookSession>>,
        records: bool,
        (claim, decided): (Arc<WriteClaim>, crate::Decided),
    ) -> Result<Written, WriteError> {
        let keyed = Keyed::job_write(key, authority, &ops);
        let authority = authority.clone();
        let answer = self.enqueue(|reply| WriteCommand {
            authority,
            origin,
            ops,
            key: Some(keyed),
            session,
            records,
            claim: Some(claim),
            mark: None,
            decided: decided.generation,
            read: decided.read,
            expect: Vec::new(),
            also: None,
            events: Vec::new(),
            seat: crate::seat::SeatSlot::Absent,
            span: crate::TraceContext::capture(),
            reply,
        })?;
        answer.recv().map_err(|_| writer_gone())?
    }

    /// True when a create of a stored record write or transaction of the job `job` made the record `id` of `collection`
    /// (review 4 of 3a, item 1; review 5, items 3 and 4): the row was made by a run of this job. Only creates count (`_writes.created`): the answer of an update, of a find or of a callback never counts,
    /// also when it holds the id, and a create in another collection does not count. The keys are read at the order numbers 0, 1,
    /// 2, … up to the first number with no stored key. A write that failed with an error that is not stored
    /// (`server_error`, for example) leaves a gap: the rows of the writes after it are not found, and a create of such
    /// an id stays a create (it fails with the error that the id exists; it never overwrites a row).
    ///
    /// # Errors
    ///
    /// As [`Database::stored_answer`]; a stored `created` that does not parse.
    pub fn job_answers_hold(&self, job: &str, collection: &CollectionName, id: &str) -> Result<bool, QueryError> {
        let user = User::server("".into(), String::new());
        let wanted = (collection.to_string(), id.to_string());
        self.with_reader(|conn| {
            // The keys of all the places of the job: a place can have no key (a failed write, or a removed stale key).
            let (first, last) = (place_key(job, 0), place_key(job, u32::MAX));
            let storage = |error: rusqlite::Error| QueryError::Storage(error.to_string());
            let mut statement = conn
                .prepare(
                    "SELECT created FROM _writes WHERE user = ?1 AND key >= ?2 AND key <= ?3 AND length(key) = length(?2) \
                     AND created IS NOT NULL",
                )
                .map_err(storage)?;
            let rows =
                statement.query_map([user.id.as_str(), first.as_str(), last.as_str()], |row| row.get::<_, String>(0)).map_err(storage)?;
            for row in rows {
                let created = row.map_err(storage)?;
                let created: Vec<(String, String)> = ferrobase_json::from_str(&created)
                    .map_err(|error| QueryError::Storage(format!("the stored creates of a job write key do not parse: {error}")))?;
                if created.contains(&wanted) {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    /// The ids that a run again takes for its creates at the place of the job key `key`, in order: `Some` when a
    /// diverged run replaced the key there (`JobWriteKey::Replace`), `None` for each other key and for no key.
    ///
    /// # Errors
    ///
    /// As [`Database::stored_answer`]; a stored `created` that does not parse.
    pub fn stored_job_ids(&self, key: &JobWriteKey) -> Result<Option<Vec<(String, String)>>, QueryError> {
        let keyed = Keyed::job_transaction(key, PayloadHash::default());
        self.with_reader(|conn| {
            let created = stored_created(conn, &keyed).map_err(|error| QueryError::Storage(error.to_string()))?;
            Ok(reused_ids(created))
        })
    }

    /// The stored answer of the job key `key` for a write of `ops` with `authority`, read on a reader connection, as
    /// [`Database::stored_answer`] (the number, with no records): the primitive of a job reads it before the guards of
    /// a `db.as(user)` write, so that a run again runs no guard.
    ///
    /// # Errors
    ///
    /// As [`Database::stored_answer`].
    pub fn stored_job_answer(
        &self,
        key: &JobWriteKey,
        authority: &Authority,
        ops: &[Op],
    ) -> Result<Option<Result<Written, WriteError>>, QueryError> {
        let keyed = Keyed::job_write(key, authority, ops);
        Ok(self.read_stored(&keyed.user, &keyed.key)?.map(|stored| match replay(stored, &keyed.hash) {
            Ok(Applied::Replayed(seq) | Applied::Committed(seq) | Applied::Unchanged(seq)) => Ok(Written { seq, records: Vec::new() }),
            Err(error) => Err(error),
        }))
    }

    /// The stored answer of the job key `key` for the events `events` ([`Database::write_job_events`]), read on a reader
    /// connection, as [`Database::stored_job_answer`]: the primitive of a job reads it first, so that a divergence sends
    /// the events again with no key and a new claim is not needed.
    ///
    /// # Errors
    ///
    /// As [`Database::stored_answer`].
    pub fn stored_job_events(
        &self,
        key: &JobWriteKey,
        events: &[crate::audit::AuditEvent],
    ) -> Result<Option<Result<u64, WriteError>>, QueryError> {
        let keyed = Keyed::job_events(key, events);
        Ok(self.read_stored(&keyed.user, &keyed.key)?.map(|stored| match replay(stored, &keyed.hash) {
            Ok(Applied::Replayed(seq) | Applied::Committed(seq) | Applied::Unchanged(seq)) => Ok(seq),
            Err(error) => Err(error),
        }))
    }

    /// What the key `key` of a `db.transaction` of a job run holds at its begin, read on a reader connection. An own key
    /// that is stored gives the JSON text of the result of the transaction's callback (`null` when none is stored), or
    /// the stored refusal (as [`WriteError::Stored`]): the callback does not run again. An order number gives
    /// `KeyReused` when a record write or an event write is stored there; else `None`, also for a stored transaction,
    /// whose callback runs again (`TxRequest::JobCheck`; G130).
    ///
    /// # Errors
    ///
    /// As [`Database::stored_answer`].
    pub fn stored_job_transaction(&self, key: &JobWriteKey) -> Result<Option<Result<String, WriteError>>, QueryError> {
        let keyed = Keyed::job_transaction(key, PayloadHash::default());
        let Some(stored) = self.read_stored(&keyed.user, &keyed.key)? else { return Ok(None) };
        Ok(match key {
            JobWriteKey::Own { .. } => {
                let result = stored.answer.clone().unwrap_or_else(|| "null".to_string());
                Some(replay(stored, &keyed.hash).map(|_| result))
            }
            JobWriteKey::Order { .. } | JobWriteKey::Replace { .. } if crate::job_tx::is_transaction_hash(&stored.hash) => None,
            JobWriteKey::Order { .. } | JobWriteKey::Replace { .. } => Some(Err(WriteError::KeyReused)),
        })
    }

    /// Stores `error`, a refusal of a guard of a job write of `ops` with `authority`, under the job key `key`, as
    /// [`Database::store_refusal_for`].
    ///
    /// # Errors
    ///
    /// As [`Database::store_refusal_for`].
    pub fn store_job_refusal(
        &self,
        key: &JobWriteKey,
        authority: &Authority,
        ops: &[Op],
        error: &WriteError,
    ) -> Result<Written, WriteError> {
        self.send_keyed_refusal(Keyed::job_write(key, authority, ops), error)
    }

    /// Puts the write in the writer's queue and returns the channel of its answer: when it returns, the command
    /// is in the queue, after each command that was sent before it.
    pub(crate) fn enqueue_write(
        &self,
        authority: Authority,
        origin: Origin,
        ops: Vec<Op>,
        key: Option<Keyed>,
        session: Option<Box<dyn HookSession>>,
        (records, mark): (bool, Option<CommitMark>),
    ) -> Result<mpsc::Receiver<Result<Written, WriteError>>, WriteError> {
        self.enqueue_decided(authority, origin, ops, key, session, (records, mark, crate::Decided::default()))
    }

    /// [`Database::enqueue_write`] with the decision of the guards of the write: the generation under which the sync hub
    /// decided them, and the rows that they read.
    fn enqueue_decided(
        &self,
        authority: Authority,
        origin: Origin,
        ops: Vec<Op>,
        key: Option<Keyed>,
        session: Option<Box<dyn HookSession>>,
        (records, mark, decided): (bool, Option<CommitMark>, crate::Decided),
    ) -> Result<mpsc::Receiver<Result<Written, WriteError>>, WriteError> {
        self.enqueue(|reply| WriteCommand {
            authority,
            origin,
            ops,
            key,
            session,
            records,
            claim: None,
            mark,
            decided: decided.generation,
            read: decided.read,
            expect: Vec::new(),
            also: None,
            events: Vec::new(),
            seat: crate::seat::SeatSlot::Absent,
            span: crate::TraceContext::capture(),
            reply,
        })
    }

    /// Puts the command that `make` makes with the sender of its answer in the writer's queue.
    fn enqueue(
        &self,
        make: impl FnOnce(Sender<Result<Written, WriteError>>) -> WriteCommand,
    ) -> Result<mpsc::Receiver<Result<Written, WriteError>>, WriteError> {
        self.not_on_writer().map_err(|error| WriteError::Storage(error.to_string()))?;
        let (reply, answer) = mpsc::channel();
        let mut command = make(reply);
        // A write with its own session checks the seat on it; a write with none takes the seat session here, on the
        // caller's thread, before the writer holds the transaction (`crate::seat`).
        if command.session.is_none() {
            command.seat = crate::seat::SeatSlot::take(self.seat_source().as_ref(), &command.ops);
        }
        self.writer.send(WriterCommand::Write(Box::new(command))).map_err(|_| writer_gone())?;
        Ok(answer)
    }

    /// Like [`Database::write`], under a write key (spec section 9), so that a write sent again applies
    /// once. The key is scoped to `user`. The hash of the parsed ops is stored with the key, in the
    /// transaction of the commit.
    ///
    /// - A key that this user used before with the same ops gives the stored answer: the same number, or
    ///   the same refusal ([`WriteError::Stored`]). No hook, no rule check and no commit run.
    /// - A key that this user used before with other ops is [`WriteError::KeyReused`].
    /// - A refusal that is a decision about the ops is stored with the key: `rule_denied`,
    ///   `invalid_row`, `rejected`, `not_found`, `conflict`, `unknown_collection`. `storage`,
    ///   `server_error`, `hook_timeout` and `server_busy` are not stored, so a retry runs the batch again.
    /// - An empty batch, and a batch whose changes cancel out, makes no commit; it returns the current number,
    ///   and the key is stored with that number (a resend gets it; another payload is `key_reused`).
    ///
    /// A key is kept for [`Options::write_key_retention`]; after the trim a repeat is a new write.
    ///
    /// # Errors
    ///
    /// As [`Database::write`], and `KeyReused`.
    pub fn write_keyed(&self, user: &User, key: &WriteKey, ops: Vec<Op>) -> Result<u64, WriteError> {
        let keyed = Keyed { user: user.clone(), key: key.clone(), hash: payload_hash(&ops), replace: None };
        self.send_write(Authority::User(user.clone()), plain_origin(Some(user)), ops, Some(keyed), None, false).map(|written| written.seq)
    }

    /// [`Database::write_keyed`] with the `mark` of a write of an impersonation session, with no session of server code:
    /// [`Database::write_keyed_marked_with`] for a user.
    ///
    /// # Errors
    ///
    /// As [`Database::write_keyed_marked_with`].
    pub fn write_keyed_marked(&self, user: &User, key: &WriteKey, ops: Vec<Op>, mark: Option<CommitMark>) -> Result<u64, WriteError> {
        let authority = Authority::User(user.clone());
        let keyed = Keyed { user: user.clone(), key: key.clone(), hash: payload_hash(&ops), replace: None };
        let answer = self.enqueue_write(authority, plain_origin(Some(user)), ops, Some(keyed), None, (false, mark))?;
        answer.recv().map_err(|_| writer_gone())?.map(|written| written.seq)
    }

    /// The stored answer of the write key `key` of `user` for `ops`, read on a reader connection: `None` when the key is
    /// not stored; else the answer that a repeat gets (the stored number with no records, the stored refusal as
    /// [`WriteError::Stored`], or [`WriteError::KeyReused`] for other ops). The sync server reads it before the guards
    /// of a batch, so that a repeat runs no guard (spec section 8.4).
    ///
    /// # Errors
    ///
    /// The read failed; [`QueryError::Stopped`] when a stop round of the writer stopped it.
    pub fn stored_answer(&self, user: &User, key: &WriteKey, ops: &[Op]) -> Result<Option<Result<Written, WriteError>>, QueryError> {
        let hash = payload_hash(ops);
        Ok(self.read_stored(user, key)?.map(|stored| match replay(stored, &hash) {
            Ok(Applied::Replayed(seq) | Applied::Committed(seq) | Applied::Unchanged(seq)) => Ok(Written { seq, records: Vec::new() }),
            Err(error) => Err(error),
        }))
    }

    /// The row of `_writes` of the key `key` of `user`, read on a reader connection.
    fn read_stored(&self, user: &User, key: &WriteKey) -> Result<Option<StoredWrite>, QueryError> {
        self.with_reader(|conn| lookup_key(conn, user, key).map_err(|error| QueryError::Storage(error.to_string())))
    }

    /// Stores `error`, a refusal of `ops` that was decided before the transaction (a guard's), under the write key `key`
    /// of `user` with the hash of `ops`, so that the same key gives the same answer with no guard call. Returns the
    /// answer that the key holds after it: the refusal (as [`WriteError::Stored`]), or the answer of a write with the
    /// key that came first. A refusal that is not a decision about the ops (`server_error`, `hook_timeout`,
    /// `server_busy`, `storage`) is not stored: the key is read again, and the answer is the stored answer of a write with
    /// the key that came first (a twin on another connection that committed while the guards ran), else the refusal as it
    /// is. So a committed write is never refused (final review of 3a, item 6).
    ///
    /// # Errors
    ///
    /// The answer of the key, as above.
    pub fn store_refusal_for(&self, user: &User, key: &WriteKey, ops: &[Op], error: &WriteError) -> Result<Written, WriteError> {
        if !error.is_decided() {
            return match self.stored_answer(user, key, ops) {
                Ok(Some(answer)) => answer,
                // No stored answer, or a failed read: the refusal answers this write, and a resend reads the key again.
                Ok(None) | Err(_) => Err(error.clone()),
            };
        }
        self.send_keyed_refusal(Keyed { user: user.clone(), key: key.clone(), hash: payload_hash(ops), replace: None }, error)
    }

    /// `store_refusal_for` of the key `keyed`.
    fn send_keyed_refusal(&self, keyed: Keyed, error: &WriteError) -> Result<Written, WriteError> {
        if !error.is_decided() {
            return Err(error.clone());
        }
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::StoreRefusal { keyed, error: error.clone(), span: crate::TraceContext::capture(), reply };
        self.writer.send(command).map_err(|_| writer_gone())?;
        answer.recv().map_err(|_| writer_gone())?
    }

    /// Replaces the provided part of the audit set (the JS entries of the registry `ferrobase.audit`) with `provided`, on
    /// the writer: each batch after the answer reads the new set, and each batch before it the old one. The writer checks
    /// each entry against its own schema, which an operation can have replaced since the caller read the entries. The
    /// declared part (the Rust packages) stays.
    ///
    /// `stamp` is the number of the live generation whose server code gave `provided`. Installs can arrive out of order
    /// (an install of a follower that read an old pool, queued behind the hold of an operation that installed a newer
    /// set), so the writer ignores a `stamp` older than the stamp of its set and answers [`AuditInstall::Stale`].
    ///
    /// An install that reaches the writer after its orderly stop (the stop of the server, which can come at once after a
    /// swap) answers [`AuditInstall::Stopped`]: no batch reads a set any more, so nothing is lost.
    ///
    /// # Errors
    ///
    /// `audit_registration` for an entry that the checks refuse: the set does not change. `server_busy` when the writer
    /// died ([`WriterEnd::Died`]).
    pub fn install_audit(&self, provided: Vec<crate::audit::AuditRegistration>, stamp: u64) -> Result<AuditInstall, DbError> {
        let (reply, answer) = mpsc::channel();
        let command = WriterCommand::Audit { provided, stamp, span: crate::TraceContext::capture(), reply };
        let answer = self.writer.send(command).ok().and_then(|()| answer.recv().ok());
        let Some(answer) = answer else { return self.audit_install_without_writer() };
        match answer {
            Ok(true) => Ok(AuditInstall::Installed),
            Ok(false) => Ok(AuditInstall::Stale),
            Err(error) => Err(DbError { code: error.code(), message: error.to_string(), field: None, reason: None }),
        }
    }

    /// The answer of an install whose command the writer did not answer: its receiver is gone, so its thread is ending,
    /// and the wait for its end is short. An orderly stop loses nothing; a writer that died refuses with `server_busy`.
    fn audit_install_without_writer(&self) -> Result<AuditInstall, DbError> {
        match self.life.wait() {
            WriterEnd::Closed => Ok(AuditInstall::Stopped),
            WriterEnd::Died => Err(DbError::from(&writer_gone())),
        }
    }

    /// The schema that the database serves now: the schema of the open, or of the last operation
    /// ([`Database::operation`]). A caller takes it once for each read, so that one read sees one schema.
    #[must_use]
    pub fn schema(&self) -> Arc<Schema> {
        self.served.snapshot().0
    }

    /// Refuses a value of `ops` above the `maxBytes` of its field, as the write does: all the ops are checked. A
    /// caller that runs guards before the write calls it first, so that no guard gets a copy of such a value.
    ///
    /// # Errors
    ///
    /// `invalid_row` with the field. An unknown collection passes: the write refuses it.
    pub fn check_max_bytes(&self, ops: &[Op]) -> Result<(), WriteError> {
        check_batch_max_bytes(&self.schema(), ops)
    }

    /// The record layer of the packages now (`Options::packages`, or the access of the last operation).
    #[must_use]
    pub fn access(&self) -> Option<Arc<PackageAccess>> {
        self.served.snapshot().1
    }

    /// The schema and the record layer of now, from one snapshot: a caller that needs both takes them here, so that it
    /// never pairs the schema of one operation with the access of another.
    #[must_use]
    pub fn served(&self) -> (Arc<Schema>, Option<Arc<PackageAccess>>) {
        self.served.snapshot()
    }

    /// Runs `work` on a second connection to the database file, outside the writer: a stored value that goes bad behind
    /// the server (a disk fault, another tool), for the tests of values that do not convert. The writer does not see the
    /// change, so, as for a real fault, the number and the horizon do not move and `on_raise` is not called. A change
    /// that the server makes goes through `with_writer` instead.
    ///
    /// # Panics
    ///
    /// When the file does not open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn behind_the_writer<T>(&self, work: impl FnOnce(&rusqlite::Connection) -> T) -> T {
        let conn = crate::connection::open(db_path(&self.dir)).expect("a second connection to the database file");
        work(&conn)
    }

    /// The sequence number of the last commit.
    ///
    /// # Errors
    ///
    /// A SQLite failure.
    pub fn seq(&self) -> Result<u64, QueryError> {
        self.with_reader(read_seq)
    }

    /// The id of this database: 64 random bits, made when the database was created and stored in
    /// `_meta('database_id')`. A client that holds data of another database can tell by it.
    ///
    /// The id changes: at an open after an unclean stop (`mark_open`), at a restore, at `ferrobase data new-id`, and in
    /// the transaction of a migration with a data step (`replace_database_id_in`), which can run while the server serves
    /// (the hold of a live operation). A reader that keeps the id reads it again to see a change; a Yjs room keeps the
    /// id of its last load, and a change of the id makes it load again (plan 2d-3 rulings 9 and 46).
    ///
    /// # Errors
    ///
    /// A SQLite failure.
    pub fn database_id(&self) -> Result<u64, QueryError> {
        self.with_reader(read_database_id)
    }

    /// The backup owner id of this database ([`backup_owner_id_of`]), or `None` when no backup made one yet.
    ///
    /// # Errors
    ///
    /// A SQLite failure, or a row that is not a backup owner id.
    pub fn backup_owner_id(&self) -> Result<Option<String>, QueryError> {
        self.with_reader(|conn| backup_owner_id_of(conn).map_err(|error| storage(error.to_string())))
    }
}

impl Database {
    /// The horizon H of `_meta('horizon')`: every tombstone with a sequence number above H still
    /// exists, so a delta from N is complete only when N >= H. It is 0 on a new database, the
    /// sequence number at the first open on a database that a binary before part 2a made, and it
    /// rises with the trim and with [`Database::raise_horizon`]; it never goes down.
    ///
    /// # Errors
    ///
    /// A SQLite failure.
    pub fn horizon(&self) -> Result<u64, QueryError> {
        self.with_reader(|conn| read_meta(conn, "horizon").map_err(storage))
    }

    /// The changes of `collections` with `after < seq <= newest`, in commit order, at most [`FOLLOW_LIMIT`] (ruling 12 of
    /// plan mail-1b). One read transaction gives the newest number, the live rows by `_seq` and the tombstones by `seq`.
    /// The rows are read with full authority: the caller is server code that decides what to do with them.
    ///
    /// # Errors
    ///
    /// `FollowError::BelowHorizon` when `after` is below the horizon. `FollowError::CollectionsChanged` when the schema has
    /// no collection of `collections` or the read has no table of one, and for a failed read while an operation installed a
    /// new schema (the schema is taken before the read transaction, so the two can be of two generations). Else
    /// `FollowError::Storage` for a SQLite failure.
    pub fn follow_read(&self, collections: &[CollectionName], after: u64) -> Result<FollowRead, FollowError> {
        let (stamp, schema) = (self.write_generation(), self.schema());
        let read = self.with_reader(|conn| follow_on(conn, &schema, collections, after));
        match read {
            Ok(FollowOutcome::Read(read)) => {
                tracing::debug!(
                    collections = collections.len(),
                    after,
                    through = read.through,
                    changes = read.changes.len(),
                    "follow read"
                );
                Ok(read)
            }
            Ok(FollowOutcome::Below(horizon)) => {
                tracing::debug!(after, horizon, "a follow read below the horizon is refused");
                Err(FollowError::BelowHorizon { horizon })
            }
            Ok(FollowOutcome::Changed) => {
                tracing::debug!(collections = collections.len(), "a followed collection is not in the schema or the database");
                Err(FollowError::CollectionsChanged)
            }
            // The writer installs a schema before it raises the generation: a new schema or a new generation means that an
            // operation ran during the read, and its error is the change of the set, not a fault of the storage.
            Err(_) if self.write_generation() != stamp || !Arc::ptr_eq(&self.schema(), &schema) => Err(FollowError::CollectionsChanged),
            Err(error) => Err(FollowError::Storage(chain_text(&error))),
        }
    }

    /// Moves the sequence number up by 1, sets the horizon to the new number, and returns it
    /// ([`raise_unstamped`]): each cursor at the old number or below is then refused. [`Database::with_writer`]
    /// calls the same code itself after a closure that changed a row of a collection, so a caller of
    /// `with_writer` does not need this; it is for a change that the database cannot see, such as
    /// a restore of a backup by another tool. The commit watch takes the new number.
    ///
    /// # Errors
    ///
    /// A stopped writer, or a SQLite failure ([`WriterError::Storage`]).
    pub fn raise_horizon(&self) -> Result<u64, WriterError> {
        // One transaction: in autocommit the move of the number and the raise of the horizon would commit apart, and a
        // reader between them would see the new number with the old horizon, and give a cursor at the new number with
        // no refusal. The closure changes no row of a collection, so the closure path does not raise again; it sees
        // `_meta.seq` move and gives the commit watch the new number.
        let horizon = self
            .with_writer(move |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                raise_unstamped(&tx)?;
                let horizon = read_meta(&tx, "horizon")?;
                tx.commit()?;
                Ok(horizon)
            })?
            .map_err(WriterError::Storage)?;
        tracing::info!(horizon, "the horizon is raised");
        Ok(horizon)
    }

    /// Runs the trim at once, on the writer thread: the tombstones older than
    /// [`Options::tombstone_retention`] and the write keys older than [`Options::write_key_retention`]
    /// go, and the horizon becomes at least the largest sequence number of a removed tombstone. A
    /// tombstone or a departure of a live watch stays for the retention of the watch when it is longer,
    /// and each removal raises its horizons of `_horizons` (`Database::horizon_of`). The
    /// writer also runs it before a write batch when [`TRIM_INTERVAL`] has passed since the last trim.
    ///
    /// # Errors
    ///
    /// A stopped writer, or a SQLite failure ([`WriterError::Storage`]).
    pub fn trim_now(&self) -> Result<TrimReport, WriterError> {
        self.not_on_writer()?;
        let (reply, answer) = mpsc::channel();
        self.writer.send(WriterCommand::Trim { span: crate::TraceContext::capture(), reply }).map_err(|_| WriterError::Stopped)?;
        answer.recv().map_err(|_| WriterError::Stopped)?
    }

    /// Stops the writer thread in order after the commands that are queued, as [`Database::close`] does (the mark of an
    /// open database goes), and waits for its end; then waits for the queries that hold a reader, and closes every
    /// reader. After it each write gives its "stopped" error ([`WriteError::Busy`], [`WriterError::Stopped`]); a read
    /// still works, on a connection that closes when the read ends. The drop does the same. A second call does only
    /// the wait for the readers.
    ///
    /// A process that opens the same data directory again (a restart of the backend in the process) calls it
    /// first, so that no commit of the old writer comes after the new one has started, and no connection of the old
    /// database stays open. Do not call it inside a read of the same database: it waits for that read.
    ///
    /// # Errors
    ///
    /// [`WriterPanicked`] when the writer thread had died (the readers are closed all the same). A later call has
    /// no writer to wait for and gives `Ok`.
    pub fn shutdown(&self) -> Result<(), WriterPanicked> {
        let handle = lock_or_inner(&self.writer_thread).take();
        let mut writer = Ok(());
        if let Some(handle) = handle {
            // A writer that stopped by itself has dropped its receiver: nothing is left to stop. The answer of the
            // stop is not needed: the end of the thread follows it.
            let (reply, _answer) = mpsc::channel();
            let _ = self.writer.send(WriterCommand::Shutdown { reply });
            // A writer thread that died has ended too; the caller gets to know.
            let joined = handle.join();
            if joined.is_err() || self.life.ended() == Some(WriterEnd::Died) {
                writer = Err(WriterPanicked);
            }
        }
        // The writer thread has ended and dropped the sender of the asks, so the checkpoint task ends after its current
        // checkpoint (ruling 30).
        if let Some(mut task) = lock_or_inner(&self.checkpoint).take() {
            task.join();
        }
        // A query that holds a reader (a task of the server whose socket has closed can still run one) ends first;
        // its reader then closes (a reader that a query gives back from now on is not kept), and so does each reader of
        // the pool. No connection of this database stays open, so the same directory can open again in the process
        // with no old handle.
        let mut state = self.lock_use();
        state.closing = true;
        self.use_changed.notify_all();
        drop(state);
        // A read as a user waits for its next request up to its hold (10 min at most): it ends first (ruling 9). Other
        // reads end by themselves, as before.
        lock_or_inner(&self.reads).end_user_reads();
        let state = self.lock_use();
        drop(self.use_changed.wait_while(state, |state| state.in_use > 0).unwrap_or_else(std::sync::PoisonError::into_inner));
        lock_or_inner(&self.readers).clear();
        writer
    }
}

/// The writer thread ended: it takes no command, or it dropped the answer of one.
struct WriterGone;

fn drain_writer_gone() -> WriteError {
    WriteError::Storage("the writer thread stopped during the drain step".into())
}

/// One step of the oldest drain, as two commands of `writer`: the oldest row of `_drains`, then its step with the
/// session that `session` gives for that row. The session is taken here, before the step goes to the writer, as the
/// session of each write is: a wait for a runtime on the writer thread would hold each write that a runtime waits
/// for.
fn drain_step_on(
    writer: &Sender<WriterCommand>,
    session: impl FnOnce(&crate::drain::Waiting) -> Result<Option<Box<dyn HookSession>>, WriteError>,
) -> Result<Result<DrainStep, WriteError>, WriterGone> {
    let (reply, answer) = mpsc::channel();
    writer.send(WriterCommand::DrainNext { reply }).map_err(|_| WriterGone)?;
    let next = match answer.recv().map_err(|_| WriterGone)? {
        Ok(Some(next)) => next,
        Ok(None) => return Ok(Ok(DrainStep::Idle)),
        Err(error) => return Ok(Err(error)),
    };
    let session = match session(&next) {
        Ok(session) => session,
        Err(error) => return Ok(Err(error)),
    };
    let (reply, answer) = mpsc::channel();
    let command = WriterCommand::DrainStep { id: next.id, session, span: crate::TraceContext::capture(), reply };
    writer.send(command).map_err(|_| WriterGone)?;
    answer.recv().map_err(|_| WriterGone)
}

/// The session of the hooks of a step of the drain `next`, from the server code of `source`: the session of a write
/// with the delete of the row. `None` with no source, with no server code, and when the server code has no hook for
/// such a write.
fn drain_session(
    source: Option<&crate::seat::SeatCodeSource>,
    next: &crate::drain::Waiting,
) -> Result<Option<Box<dyn HookSession>>, WriteError> {
    let Some(source) = source else { return Ok(None) };
    // The step drops a drain whose collection is not a name.
    let Ok(collection) = CollectionName::parse(&next.collection) else { return Ok(None) };
    let ops = [Op::Delete { collection, id: RowId::from(next.row.as_str()) }];
    match std::panic::catch_unwind(AssertUnwindSafe(|| source().map(|code| code.session(&ops)))) {
        Ok(None) => Ok(None),
        Ok(Some(Ok(session))) => Ok(session),
        Ok(Some(Err(crate::session::Busy))) => Err(WriteError::Busy),
        Err(payload) => Err(WriteError::ServerError(format!(
            "the server code panicked when it gave the session of a drain step: {}",
            panic_message(payload)
        ))),
    }
}

/// How long the drain runner waits before it tries again after a step that gave an error (no runtime was free, a
/// storage error).
const DRAIN_RETRY: Duration = Duration::from_secs(1);

/// The loop of the drain runner, on its own thread (`Options::drain_runner`): after each wake it runs the steps
/// (`drain_step_on`, with the sessions of the server code of `code`) until no delete waits. It runs no step before a
/// code source is attached (`Database::attach_seat_code`). The writer wakes it after a command that accepted a delete
/// and one time at its start; the attach and the end of the read-only mode wake it too. A step
/// that gives `read_only` ends the round: the end of the mode is the next wake. After another error the runner tries
/// again after [`DRAIN_RETRY`] or at the next wake. The loop ends when the writer is gone, or when the database and
/// the writer dropped their senders of `woken`.
fn drain_runner(writer: &Sender<WriterCommand>, code: &Mutex<Option<crate::seat::SeatCodeSource>>, woken: &mpsc::Receiver<()>) {
    let mut retry = false;
    loop {
        if retry {
            if woken.recv_timeout(DRAIN_RETRY) == Err(mpsc::RecvTimeoutError::Disconnected) {
                return;
            }
        } else if woken.recv().is_err() {
            return;
        }
        // One round serves each wake that came so far.
        while woken.try_recv().is_ok() {}
        retry = false;
        loop {
            // Before the attach no step runs: a step with no session would skip the hooks of the app. A process that
            // attaches no code (a command with no server) runs no step; the drain waits for the server.
            let Some(source) = lock_or_inner(code).clone() else { break };
            match drain_step_on(writer, |next| drain_session(Some(&source), next)) {
                Ok(Ok(DrainStep::Idle) | Err(WriteError::ReadOnly)) => break,
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(event = "drain_waits", code = error.code(), error = %error, "a drain step gave an error; the runner tries again");
                    retry = true;
                    break;
                }
                Err(WriterGone) => return,
            }
        }
    }
}

impl Drop for Database {
    /// [`Database::shutdown`]: the orderly stop of [`Database::close`] when the writer still runs (a writer that
    /// stopped has no receiver, and the send fails at once), then the end of its thread and of every reader.
    fn drop(&mut self) {
        // The drop has no one to tell about a writer that died; `shutdown` is the call that reports it.
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cause of a `storage` error of a read names SQLite's primary and extended code.
    #[test]
    fn a_storage_error_of_sqlite_names_its_codes() {
        let busy = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY_SNAPSHOT), None);
        let QueryError::Storage(cause) = storage(busy) else { panic!("not a storage error") };
        assert!(cause.contains("(SQLite code 5, extended code 517)"), "{cause}");
    }

    thread_local! {
        static TRACED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn trace(event: rusqlite::trace::TraceEvent<'_>) {
        if let rusqlite::trace::TraceEvent::Stmt(_, statement) = event {
            TRACED.with(|traced| traced.borrow_mut().push(statement.to_string()));
        }
    }

    #[test]
    fn the_open_mark_commits_with_full_before_the_connection_changes_to_normal() {
        let dir = ferrobase_testlog::private_tempdir();
        let mut conn = open_writer_connection(dir.path(), &ScopeFlag::default(), &OwnerRole::default()).unwrap();
        conn.trace_v2(rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT, Some(trace));
        assert_eq!(mark_open(&mut conn, Durability::Normal).unwrap(), None, "a new database was not open");
        conn.trace_v2(rusqlite::trace::TraceEventCodes::empty(), None);
        let traced = TRACED.with(|traced| traced.borrow().clone());
        let wanted = [
            "PRAGMA synchronous = FULL",
            "INSERT OR REPLACE INTO _meta (key, value) VALUES ('open', 1)",
            "COMMIT",
            "PRAGMA synchronous = NORMAL",
        ];
        let order: Vec<&str> = traced.iter().map(String::as_str).filter(|statement| wanted.contains(statement)).collect();
        assert_eq!(order, wanted, "all traced statements: {traced:?}");
    }

    /// No end path that the tests can reach leaves a transaction open (the integration tests assert that the
    /// event `transaction_left_open` is absent), so the function itself is tested here with one left open.
    #[test]
    fn close_open_transaction_closes_a_transaction_that_an_end_path_left_open_and_says_so() {
        let dir = ferrobase_testlog::private_tempdir();
        let conn = open_writer_connection(dir.path(), &ScopeFlag::default(), &OwnerRole::default()).unwrap();
        assert_eq!(close_open_transaction(&conn, "unit"), Ok(false), "nothing to close");
        conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO _meta (key, value) VALUES ('left', 1);").unwrap();
        assert!(!conn.is_autocommit());
        assert_eq!(close_open_transaction(&conn, "unit"), Ok(true), "it had to close one");
        assert!(conn.is_autocommit());
        let left: i64 = conn.query_row("SELECT count(*) FROM _meta WHERE key = 'left'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "the open transaction was rolled back, not committed");
    }

    #[test]
    fn a_commit_waits_for_the_disk_by_the_durability_of_the_options() {
        let synchronous = |options: Options| {
            let dir = ferrobase_testlog::private_tempdir();
            let schema =
                Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
            let db = Database::open(dir.path(), schema, options).unwrap();
            db.with_writer(|conn| conn.query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0)).unwrap()).unwrap()
        };
        // 1 is NORMAL, 0 is OFF.
        assert_eq!(synchronous(Options::default()), 1);
        assert_eq!(synchronous(Options { durability: Durability::Off, ..Options::default() }), 0);
    }

    #[test]
    fn the_writer_and_each_reader_enforce_foreign_keys() {
        let dir = ferrobase_testlog::private_tempdir();
        let pragma = |conn: &Connection| conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(pragma(&open_writer_connection(dir.path(), &ScopeFlag::default(), &OwnerRole::default()).unwrap()), 1);
        assert_eq!(pragma(&open_reader(dir.path(), 0).unwrap().conn), 1);
    }

    /// Double-quoted text is off on each connection (the ruling in the data core spec): `"x"` is a name only.
    #[test]
    fn the_writer_and_each_reader_have_double_quoted_text_off() {
        use rusqlite::config::DbConfig;
        let dir = ferrobase_testlog::private_tempdir();
        let quotes = |conn: &Connection| {
            (conn.db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML).unwrap(), conn.db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL).unwrap())
        };
        assert_eq!(quotes(&open_writer_connection(dir.path(), &ScopeFlag::default(), &OwnerRole::default()).unwrap()), (false, false));
        assert_eq!(quotes(&open_reader(dir.path(), 0).unwrap().conn), (false, false));
        let db = Database::open(dir.path(), Schema::default(), Options::default()).unwrap();
        let missing = db.with_reader(|conn| conn.query_row(r#"SELECT "missing""#, [], |r| r.get::<_, String>(0)).map_err(storage));
        assert!(matches!(&missing, Err(QueryError::Storage(m)) if m.starts_with(r#"no such column: "missing""#)), "{missing:?}");
    }

    #[test]
    fn after_open_the_writer_and_a_pooled_reader_enforce_foreign_keys() {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        let read = |conn: &Connection| conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0));
        assert_eq!(db.with_writer(move |conn| read(conn).unwrap()).unwrap(), 1);
        assert_eq!(db.with_reader(|conn| read(conn).map_err(storage)).unwrap(), 1);
    }

    /// A burst of queries opens a reader for each; afterwards the pool keeps at most `MAX_IDLE_READERS`
    /// of them and closes the others, so that the burst does not hold file descriptors for ever.
    #[test]
    fn after_a_burst_of_50_concurrent_reads_the_pool_keeps_at_most_the_bound() {
        const BURST: usize = 50;
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        // Every read waits until all 50 hold a reader, so 50 readers are open at once.
        let all_open = std::sync::Barrier::new(BURST);
        std::thread::scope(|scope| {
            for _ in 0..BURST {
                ferrobase_spawn::spawn_scoped(scope, || {
                    db.with_reader(|conn| {
                        all_open.wait();
                        read_seq(conn)
                    })
                    .unwrap()
                });
            }
        });
        let idle = db.readers.lock().unwrap().len();
        assert!((1..=MAX_IDLE_READERS).contains(&idle), "{idle} idle readers");
        assert_eq!(db.seq().unwrap(), 0, "a kept reader still works");
    }

    /// Plan 9-1, ruling 11: `Options::readers` sizes the pool of readers. The open makes `open` readers, and after a
    /// burst the pool keeps `max_idle` of them.
    #[test]
    fn the_readers_of_the_options_size_the_pool() {
        use std::os::unix::fs::PermissionsExt as _;
        const BURST: usize = 20;
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
        let readers = Readers { open: 3, max_idle: 5 };
        let db = Database::open(dir.path(), schema, Options { readers, ..Options::default() }).unwrap();
        assert_eq!(db.readers(), readers);
        assert_eq!(db.readers.lock().unwrap().len(), 3, "the open makes `open` readers");
        let all_open = std::sync::Barrier::new(BURST);
        std::thread::scope(|scope| {
            for _ in 0..BURST {
                ferrobase_spawn::spawn_scoped(scope, || {
                    db.with_reader(|conn| {
                        all_open.wait();
                        read_seq(conn)
                    })
                    .unwrap()
                });
            }
        });
        assert_eq!(db.readers.lock().unwrap().len(), 5, "the pool keeps `max_idle` readers after the burst");
    }

    /// CI fix 4 of plan test-e2e: an instant count of the idle readers sees the readers that reads hold at that instant
    /// (0 while `open` reads run, as background reads of an org after its open can), and
    /// `idle_readers_when_free_for_tests` waits until the reads gave their readers back, and counts them all.
    #[test]
    fn the_idle_count_when_free_waits_for_the_reads_that_hold_readers() {
        use std::os::unix::fs::PermissionsExt as _;
        /// A failure path only: the reads end when the test lets them go.
        const HANG_GUARD: Duration = Duration::from_secs(60);
        const OPEN: usize = 3;
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
        let readers = Readers { open: OPEN, max_idle: OPEN };
        let db = Database::open(dir.path(), schema, Options { readers, ..Options::default() }).unwrap();
        // The reads and the test thread: each read holds its reader from the first wait to the second.
        let (all_in, let_go) = (std::sync::Barrier::new(OPEN + 1), std::sync::Barrier::new(OPEN + 1));
        std::thread::scope(|scope| {
            for _ in 0..OPEN {
                ferrobase_spawn::spawn_scoped(scope, || {
                    db.with_reader(|conn| {
                        all_in.wait();
                        let_go.wait();
                        read_seq(conn)
                    })
                    .unwrap()
                });
            }
            all_in.wait();
            assert_eq!(db.idle_readers_for_tests(), 0, "each reader of the pool is in a read");
            let counted = ferrobase_spawn::spawn_scoped(scope, || db.idle_readers_when_free_for_tests(HANG_GUARD));
            let_go.wait();
            assert_eq!(counted.join().unwrap(), Some(OPEN), "the count waits until each read gave its reader back");
        });
    }

    /// Review of Task 21, item 3: a writer thread that panicked makes `shutdown` fail with `WriterPanicked`, so a
    /// caller can report it. The second call has nothing to wait for.
    #[test]
    fn shutdown_reports_a_writer_thread_that_panicked() {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.kill_writer_for_tests();
        assert!(matches!(db.shutdown(), Err(WriterPanicked)));
        assert!(db.shutdown().is_ok(), "the second call");
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        assert!(db.shutdown().is_ok(), "a writer that did not panic");
    }

    /// Group 4 fixes, item 4: `shutdown` waits for a query that holds a reader, then closes every connection. A read
    /// after it still works, on a connection that closes when the read ends.
    #[test]
    fn shutdown_waits_for_a_reader_in_use_and_leaves_no_connection_open() {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), r#"{"formatVersion":7,"collections":{}}"#).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        assert!(db.open_connections() >= 2, "the writer and the readers of the pool are open");
        let order = Mutex::new(Vec::new());
        let (started, has_started) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let (db, order) = (&db, &order);
        std::thread::scope(|scope| {
            ferrobase_spawn::spawn_scoped(scope, move || {
                db.with_reader(|conn| {
                    started.send(()).unwrap();
                    released.recv().unwrap();
                    order.lock().unwrap().push("the query ended");
                    read_seq(conn)
                })
                .unwrap();
            });
            has_started.recv().unwrap();
            ferrobase_spawn::spawn_scoped(scope, || {
                db.shutdown().unwrap();
                assert_eq!(db.lock_use().in_use, 0, "shutdown returned while a query held a reader");
                order.lock().unwrap().push("shutdown returned");
            });
            // An event, not a time: `shutdown` has stopped the writer and waits for the reader.
            db.wait_until_closing();
            release.send(()).unwrap();
        });
        assert_eq!(*order.lock().unwrap(), ["the query ended", "shutdown returned"]);
        assert_eq!(db.open_connections(), 0);
        assert_eq!(db.seq().unwrap(), 0, "a read after shutdown works");
        assert_eq!(db.open_connections(), 0, "the connection of a read after shutdown closes with the read");
    }

    /// The constraints of the table are a backstop behind the checks of the write path: their
    /// failures must keep the client's codes.
    #[test]
    fn a_constraint_failure_maps_to_invalid_row_or_conflict_never_to_storage() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE p (id TEXT PRIMARY KEY) STRICT;
             CREATE TABLE c (id TEXT PRIMARY KEY, p TEXT REFERENCES p(id) ON DELETE RESTRICT,
                 e TEXT CHECK (e IN ('a')), n INTEGER NOT NULL DEFAULT 0, j TEXT CHECK (json_valid(j))) STRICT;
",
        )
        .unwrap();
        let (p1, c1, c2, nobody) = (crate::test_id("p1"), crate::test_id("c1"), crate::test_id("c2"), crate::test_id("nobody"));
        conn.execute("INSERT INTO p VALUES (?1)", [&p1]).unwrap();
        conn.execute("INSERT INTO c (id, p) VALUES (?1, ?2)", [&c1, &p1]).unwrap();
        let name = CollectionName::parse("demo/c").unwrap();
        let id = RowId::from(c2.as_str());
        let failed = |sql: &str, params: &[&String], statement: Statement| {
            sqlite_error(&name, &id, None, statement, conn.execute(sql, rusqlite::params_from_iter(params)).unwrap_err())
        };
        let cases: [(&str, Vec<&String>, Statement, &str, &str); 8] = [
            ("INSERT INTO c (id, p) VALUES (?1, ?2)", vec![&c2, &nobody], Statement::Insert, "invalid_row", "FOREIGN KEY"),
            ("UPDATE c SET p = ?1", vec![&nobody], Statement::Update, "invalid_row", "FOREIGN KEY"),
            ("INSERT INTO c (id, e) VALUES (?1, 'z')", vec![&c2], Statement::Insert, "invalid_row", "e IN"),
            ("INSERT INTO c (id, j) VALUES (?1, '{')", vec![&c2], Statement::Insert, "invalid_row", "json_valid"),
            ("INSERT INTO c (id, n) VALUES (?1, NULL)", vec![&c2], Statement::Insert, "invalid_row", "c.n"),
            ("INSERT INTO c (id, n) VALUES (?1, 'text')", vec![&c2], Statement::Insert, "invalid_row", "c.n"),
            ("INSERT INTO c (id) VALUES (?1)", vec![&c1], Statement::Insert, "conflict", "exists already"),
            ("DELETE FROM p WHERE id = ?1", vec![&p1], Statement::Delete, "conflict", "onDelete restrict"),
        ];
        for (sql, params, statement, code, text) in cases {
            let error = failed(sql, &params, statement);
            assert_eq!(error.code(), code, "{sql}: {error}");
            assert!(error.to_string().contains(text), "{sql}: {error}");
        }
    }

    /// A named check of a trigger is a refusal of the row, and the length check of a group name names its field;
    /// a trigger message that is not on the list stays a storage error.
    #[test]
    fn a_check_trigger_message_names_its_field() {
        let name = CollectionName::parse("user_groups").unwrap();
        let id = RowId::from(crate::test_id("g1").as_str());
        let trigger = |message: &str| {
            let failure = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER);
            let error = rusqlite::Error::SqliteFailure(failure, Some(message.to_string()));
            sqlite_error(&name, &id, None, Statement::Insert, error)
        };
        let refused = trigger("group_name_length");
        assert_eq!(refused.code(), "invalid_row");
        assert_eq!(refused.field(), Some("name"));
        assert_eq!(trigger("another_trigger_message").code(), "storage");
    }

    /// A UNIQUE failure names the fields of its index and no row: from SQLite's column list, or from the index name
    /// that SQLite gives, resolved by the schema. A failure on `id` names the caller's id. A text with no fields (no
    /// text, or an index name that the schema does not have) is a storage error with its cause, never an empty list.
    #[test]
    fn a_unique_failure_names_the_fields_of_its_index() {
        let schema = Schema::from_compiled(
            &crate::PackageName::parse("demo").unwrap(),
            r#"{"formatVersion":7,"collections":{"c":{
                "fields":{"a":{"type":"text","required":false},"b":{"type":"text","required":false}},
                "indexes":[{"fields":["a"],"unique":true},{"fields":["a","b"],"unique":true}],
                "rules":{}}}}"#,
        )
        .unwrap();
        let name = CollectionName::parse("demo/c").unwrap();
        let spec = &schema.collections[&name];
        let id = RowId::from(crate::test_id("c1").as_str());
        let failure = |detail: Option<&str>| unique_failure(&name, &id, Some(spec), detail);
        let taken =
            |fields: &[&str]| WriteError::Taken { collection: name.clone(), fields: fields.iter().map(ToString::to_string).collect() };
        assert_eq!(failure(Some("UNIQUE constraint failed: demo_c.a")), taken(&["a"]));
        assert_eq!(failure(Some("UNIQUE constraint failed: demo_c.a, demo_c.b")), taken(&["a", "b"]));
        assert_eq!(failure(Some("UNIQUE constraint failed: index 'ix_demo_c:a,b'")), taken(&["a", "b"]));
        assert_eq!(failure(Some("UNIQUE constraint failed: demo_c.id")), WriteError::Conflict { collection: name.clone(), id: id.clone() });
        for detail in [None, Some("UNIQUE constraint failed: index 'ix_demo_c:z'"), Some("UNIQUE constraint failed: "), Some("other")] {
            let error = failure(detail);
            assert_eq!(error.code(), "storage", "{detail:?}: {error}");
        }
        assert_eq!(taken(&["a"]).field(), Some("a"), "an index on one field names it as the field at fault");
        assert_eq!(taken(&["a", "b"]).field(), None, "an index on several fields has no one field at fault");
        assert!(taken(&["a", "b"]).to_string().contains("a, b"));
    }

    /// `items`: an indexed `title`, an unindexed `rank`, an enum `state`, and `secret`, readable by the
    /// row's owner. Its table in the canonical form of the migration generator, with the index on `title`.
    const WINDOW_SCHEMA: &str = r#"{"formatVersion":7,"collections":{"items":{
        "fields":{
            "title":{"type":"text","required":false},
            "rank":{"type":"int","required":false},
            "state":{"type":"enum","values":["a","b"],"required":false},
            "owner":{"type":"text","required":true},
            "secret":{"type":"int","required":false,"read":{"owner":{"_eq":{"_user":"id"}}}}},
        "indexes":[{"fields":["title"],"unique":false}],
        "rules":{"read":{},"create":{},"update":{},"delete":{}}}}}"#;

    const WINDOW_DDL: &str = r#"CREATE TABLE "demo_items" ("id" TEXT PRIMARY KEY, "owner" TEXT NOT NULL,
        "rank" INTEGER CHECK ("rank" BETWEEN -9007199254740991 AND 9007199254740991), "secret" INTEGER CHECK ("secret" BETWEEN -9007199254740991 AND 9007199254740991),
        "state" TEXT CHECK ("state" IN ('a', 'b')), "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
        CREATE INDEX "ix_demo_items:_seq" ON "demo_items" ("_seq");
        CREATE INDEX "ix_demo_items:title" ON "demo_items" ("title");"#;

    fn window_schema() -> Schema {
        Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), WINDOW_SCHEMA).unwrap()
    }

    fn asc_last(field: &str) -> OrderTerm {
        OrderTerm { field: field.into(), direction: crate::Direction::Asc, nulls: crate::Nulls::Last }
    }

    fn member() -> User {
        crate::scalar::test_user(crate::test_id("alice"), "member")
    }

    fn as_member() -> Authority {
        Authority::User(member())
    }

    #[test]
    fn the_order_by_has_binary_text_explicit_nulls_and_the_id_last() {
        let schema = window_schema();
        let items = &schema.collections[&CollectionName::parse("demo/items").unwrap()];
        let checked = |order: &[OrderTerm]| -> crate::FilterSql {
            let order = items.checked_order(order, &Extent::All, &as_member()).unwrap();
            items.query_sql("demo_items", None, order, &as_member())
        };
        let desc_first = |field: &str| OrderTerm { field: field.into(), direction: crate::Direction::Desc, nulls: crate::Nulls::First };
        let asc_first = |field: &str| OrderTerm { field: field.into(), direction: crate::Direction::Asc, nulls: crate::Nulls::First };
        let sql = checked(&[desc_first("title"), asc_last("rank"), asc_first("secret")]);
        assert_eq!(
            sql.order_by,
            r#"r."title" COLLATE BINARY DESC NULLS FIRST, r."rank" ASC NULLS LAST, r."__m_secret" ASC NULLS FIRST, r."id" COLLATE BINARY ASC"#
        );
        assert!(sql.source.contains(r#"AS "__m_secret""#), "{}", sql.source);
        assert_eq!(sql.condition, "(1)");
        let plain = checked(&[asc_last("state")]);
        assert_eq!(plain.order_by, r#"r."state" COLLATE BINARY ASC NULLS LAST, r."id" COLLATE BINARY ASC"#);
        assert_eq!(plain.source, r#""demo_items" AS r"#);
        let id_only = checked(&[OrderTerm { field: "id".into(), direction: crate::Direction::Desc, nulls: crate::Nulls::Last }]);
        assert_eq!(id_only.order_by, r#"r."id" COLLATE BINARY DESC NULLS LAST, r."id" COLLATE BINARY ASC"#);
        assert_eq!(items.query_sql("demo_items", None, CheckedOrder::ID, &as_member()).order_by, r#"r."id" COLLATE BINARY ASC"#);
    }

    /// The plans of the two statements of a window, from the statement texts that `end_value` and
    /// `select_rows` run (`end_value_statement`, `select_statement`) over the conditions that
    /// `query_ordered` builds. With an index on the first term's field, the end value walks the index and
    /// stops at the `limit`-th row, and the window searches the index for its range: neither reads the
    /// whole table. A field with no index scans the table once in each statement.
    #[test]
    fn a_window_on_an_indexed_field_reads_the_index_and_not_the_whole_table() {
        let dir = ferrobase_testlog::private_tempdir();
        let db = Database::open(dir.path(), window_schema(), Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(WINDOW_DDL)).unwrap().unwrap();
        let name = CollectionName::parse("demo/items").unwrap();
        let schema = db.schema();
        let definition = Database::definition(&schema, &name).unwrap();
        let explain = |text: &str, params: &[Scalar]| -> Vec<String> {
            db.with_reader(|conn| {
                let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
                let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).map_err(storage)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(storage)
            })
            .unwrap()
        };
        let plans = |field: &str, value: Scalar| {
            let terms = [asc_last(field)];
            let order = definition.checked_order(&terms, &Extent::Limit(5), &as_member()).unwrap();
            let base = Database::condition(&schema, definition, &as_member(), &name, None, order).unwrap();
            let (text, params) = end_value_statement(&base, order, 5).unwrap();
            let end = explain(&text, &params);
            let range = effective_filter(None, order.terms(), &WindowEnd::Until(value));
            let window = Database::condition(&schema, definition, &as_member(), &name, range.as_ref(), order).unwrap();
            let (text, params) = select_statement(&window, Some(MAX_SNAPSHOT_ROWS + 1)).unwrap();
            (end, explain(&text, &params))
        };
        let (end, rows) = plans("title", Scalar::Text("m".into()));
        assert_eq!(end, [r#"SCAN r USING COVERING INDEX ix_demo_items:title"#], "{end:?}");
        assert!(rows[0].starts_with(r#"SEARCH r USING INDEX ix_demo_items:title (title<?)"#), "{rows:?}");
        let (end, rows) = plans("rank", Scalar::Int(5));
        assert_eq!(end, ["SCAN r", "USE TEMP B-TREE FOR ORDER BY"]);
        assert_eq!(rows, ["SCAN r", "USE TEMP B-TREE FOR ORDER BY"]);
    }

    /// `authors`, readable when public or own, with a field that only its owner reads; `comments`, with
    /// the same rules and an index on `note`; `loose`, with no index on `note`.
    const EXPAND_SCHEMA: &str = r#"{"formatVersion":7,"collections":{
        "notes":{"fields":{},"indexes":[],"rules":{"read":{}}},
        "authors":{"fields":{
            "owner":{"type":"text","required":true},
            "private":{"type":"bool","required":true},
            "secret":{"type":"text","required":false,"read":{"owner":{"_eq":{"_user":"id"}}}}},
            "indexes":[],
            "rules":{"read":{"_or":[{"private":{"_eq":false}},{"owner":{"_eq":{"_user":"id"}}}]}}},
        "comments":{"fields":{
            "note":{"type":"relation","target":"notes","onDelete":"cascade","required":false},
            "owner":{"type":"text","required":true},
            "private":{"type":"bool","required":true},
            "secret":{"type":"text","required":false,"read":{"owner":{"_eq":{"_user":"id"}}}}},
            "indexes":[{"fields":["note"],"unique":false}],
            "rules":{"read":{"_or":[{"private":{"_eq":false}},{"owner":{"_eq":{"_user":"id"}}}]}}},
        "loose":{"fields":{
            "note":{"type":"relation","target":"notes","onDelete":"cascade","required":false}},
            "indexes":[],
            "rules":{"read":{}}}}}"#;

    const EXPAND_DDL: &str = r#"CREATE TABLE "demo_notes" ("id" TEXT PRIMARY KEY, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
        CREATE TABLE "demo_authors" ("id" TEXT PRIMARY KEY, "owner" TEXT NOT NULL, "private" INTEGER NOT NULL CHECK ("private" IN (0, 1)), "secret" TEXT,
            "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
        CREATE TABLE "demo_comments" ("id" TEXT PRIMARY KEY, "note" TEXT REFERENCES "demo_notes"("id") ON DELETE CASCADE, "owner" TEXT NOT NULL,
            "private" INTEGER NOT NULL CHECK ("private" IN (0, 1)), "secret" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
        CREATE INDEX "ix_demo_comments:note" ON "demo_comments" ("note");
        CREATE TABLE "demo_loose" ("id" TEXT PRIMARY KEY, "note" TEXT REFERENCES "demo_notes"("id") ON DELETE CASCADE,
            "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;"#;

    /// The plans of the statements of an expansion (spec section 6.4, fact X7), from the statement texts
    /// that `query_expanded` runs (`ids_statement`, `children_statement`) over the
    /// conditions that they build: a forward node searches the target's primary key for its keys; a back
    /// node searches the index on the child's field for its parents, with the read rule in the window's
    /// source. With no index on the field, the children query scans the table (which `expand_plan` refuses).
    #[test]
    fn an_expansion_reads_a_forward_node_by_primary_key_and_a_back_node_by_the_index_on_its_field() {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), EXPAND_SCHEMA).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(EXPAND_DDL)).unwrap().unwrap();
        let explain = |text: &str, params: &[Scalar]| -> Vec<String> {
            db.with_reader(|conn| {
                let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
                let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).map_err(storage)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(storage)
            })
            .unwrap()
        };
        let schema = db.schema();
        let condition = |short: &str| {
            let name = CollectionName::parse(&format!("demo/{short}")).unwrap();
            let definition = Database::definition(&schema, &name).unwrap();
            Database::condition(&schema, definition, &as_member(), &name, None, CheckedOrder::ID).unwrap()
        };
        let keys = [crate::test_id("a1"), crate::test_id("a2"), crate::test_id("a3")].map(|id| RowId::from(id.as_str()));
        let keys: Vec<&RowId> = keys.iter().collect();

        let ids: Vec<Scalar> = keys.iter().map(|id| Scalar::Text(id.to_string())).collect();
        // The read rule's SQL is that of `RowRule::to_sql` (tested there); here: where it stands.
        let (text, params) = ids_statement(&condition("authors"), &keys).unwrap();
        let prefix = r#"SELECT r."id", r."owner", r."private", r."secret", r."_version" FROM "demo_authors" AS r WHERE (("#;
        let suffix = r#")) AND r."id" IN (?, ?, ?) ORDER BY r."id" COLLATE BINARY ASC"#;
        assert!(text.starts_with(prefix) && text.ends_with(suffix), "{text}");
        assert!(params.ends_with(&ids), "{params:?}");
        let forward = explain(&text, &params);
        // A search of the primary key for each key, and no scan of the target table.
        assert!(forward.iter().any(|step| step.starts_with("SEARCH r USING") && step.ends_with("(id=?)")), "{forward:?}");
        assert!(!forward.iter().any(|step| step == "SCAN r" || step.starts_with("SCAN r ")), "{forward:?}");

        let (text, params) = children_statement(&condition("comments"), "note", &keys, 2).unwrap();
        let prefix = concat!(
            r#"SELECT "id", "note", "owner", "private", "secret", "_version" FROM (SELECT r."id", r."note", r."owner", r."private", r."secret", r."_version", "#,
            r#"ROW_NUMBER() OVER (PARTITION BY r."note" ORDER BY r."id" COLLATE BINARY) AS "__n" FROM "demo_comments" AS r WHERE (("#
        );
        let suffix = r#")) AND r."note" IN (?, ?, ?)) WHERE "__n" <= ? ORDER BY "note" COLLATE BINARY, "id" COLLATE BINARY"#;
        assert!(text.starts_with(prefix) && text.ends_with(suffix), "{text}");
        let mut tail = ids.clone();
        tail.push(Scalar::Int(3));
        assert!(params.ends_with(&tail), "the parents, then the cap + 1: {params:?}");
        let back = explain(&text, &params);
        // Fact X7: the window's source searches the index on the child's field; it never scans the table.
        assert!(back.iter().any(|step| step.starts_with("SEARCH r USING INDEX") && step.ends_with("(note=?)")), "{back:?}");
        assert!(!back.iter().any(|step| step == "SCAN r" || step.starts_with("SCAN r ")), "{back:?}");

        let (text, params) = children_statement(&condition("loose"), "note", &keys, 2).unwrap();
        let unindexed = explain(&text, &params);
        assert!(unindexed.iter().any(|step| step == "SCAN r"), "{unindexed:?}");
    }

    /// The plan of a key read (spec section 17, item 3; `tests/key_facts.rs`) from the statement that
    /// `query_keys` runs (`key_condition`, `select_statement`): on `id` a search of the primary key, on an
    /// indexed relation a search of its index, each for the values of the one bound JSON list. No scan of
    /// the table, whatever the number of values.
    #[test]
    fn a_key_read_searches_the_primary_key_or_the_index_of_its_relation_and_never_scans_the_table() {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), EXPAND_SCHEMA).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(EXPAND_DDL)).unwrap().unwrap();
        let explain = |text: &str, params: &[Scalar]| -> Vec<String> {
            db.with_reader(|conn| {
                let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
                let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).map_err(storage)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(storage)
            })
            .unwrap()
        };
        let comments = CollectionName::parse("demo/comments").unwrap();
        for count in [1, 500, 10_000] {
            let values: Vec<RowId> = (0..count).map(|index| RowId::from(crate::test_id(&format!("v{index}")))).collect();
            let list = Scalar::Text(serde_json::to_string(&values).unwrap());
            for (field, search) in [
                ("id", "SEARCH r USING INDEX sqlite_autoindex_demo_comments_1 (id=?)"),
                ("note", "SEARCH r USING INDEX ix_demo_comments:note (note=?)"),
            ] {
                let schema = db.schema();
                let key = schema.key_field(&comments, field).unwrap();
                let condition = Database::key_condition(&schema, &as_member(), &key, &values).unwrap();
                let (text, params) = select_statement(&condition, Some(MAX_SNAPSHOT_ROWS + 1)).unwrap();
                let suffix =
                    format!(r#" AND (r."{field}" IN (SELECT value FROM json_each(?))) ORDER BY r."id" COLLATE BINARY ASC LIMIT ?"#);
                assert!(text.ends_with(&suffix), "{text}");
                assert!(params.ends_with(&[list.clone(), Scalar::Int(10_001)]), "the list is one bound value before the limit");
                let plan = explain(&text, &params);
                assert_eq!(plan.first().map(String::as_str), Some(search), "{field}, {count} values: {plan:?}");
                assert!(plan.iter().any(|step| step == "SCAN json_each VIRTUAL TABLE INDEX 1:"), "{plan:?}");
                assert!(!plan.iter().any(|step| step == "SCAN r" || step.starts_with("SCAN r ")), "{field}, {count} values: {plan:?}");
            }
        }
    }

    /// The plan of a key read on a dependent collection (its read rule has `_exists`; `tests/key_facts.rs`,
    /// `keys_item3_an_in_json_each_on_a_dependent_collection_...`): the key still drives the search (the
    /// primary key for `id`, the relation's index for `note`), and the `exists` is a correlated subquery that
    /// searches the other table's primary key. No scan of either table.
    #[test]
    fn a_key_read_on_a_dependent_collection_searches_by_the_key_and_the_exists_by_primary_key() {
        const SCHEMA: &str = r#"{"formatVersion":7,"collections":{
            "notes":{"fields":{"private":{"type":"bool","required":true}},"indexes":[],"rules":{"read":{}}},
            "tasks":{"fields":{
                "note":{"type":"relation","target":"notes","onDelete":"cascade","required":true}},
                "indexes":[{"fields":["note"],"unique":false}],
                "rules":{"read":{"_exists":{"_collection":"notes","_on":{"id":{"_field":"note"},"private":false}}}}}}}"#;
        const DDL: &str = r#"CREATE TABLE "dep_notes" ("id" TEXT PRIMARY KEY, "private" INTEGER NOT NULL CHECK ("private" IN (0, 1)),
                "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
            CREATE TABLE "dep_tasks" ("id" TEXT PRIMARY KEY, "note" TEXT NOT NULL REFERENCES "dep_notes"("id") ON DELETE CASCADE,
                "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
            CREATE INDEX "ix_dep_tasks:note" ON "dep_tasks" ("note");"#;
        let dir = ferrobase_testlog::private_tempdir();
        let mut schema = Schema::from_compiled(&crate::PackageName::parse("dep").unwrap(), SCHEMA).unwrap();
        schema.validate().unwrap();
        let tasks = CollectionName::parse("dep/tasks").unwrap();
        assert!(schema.is_dependent(&tasks));
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(DDL)).unwrap().unwrap();
        let explain = |text: &str, params: &[Scalar]| -> Vec<String> {
            db.with_reader(|conn| {
                let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
                let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).map_err(storage)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(storage)
            })
            .unwrap()
        };
        for count in [1, 500, 10_000] {
            let values: Vec<RowId> = (0..count).map(|index| RowId::from(crate::test_id(&format!("v{index}")))).collect();
            for (field, search) in [
                ("id", "SEARCH r USING INDEX sqlite_autoindex_dep_tasks_1 (id=?)"),
                ("note", "SEARCH r USING INDEX ix_dep_tasks:note (note=?)"),
            ] {
                let schema = db.schema();
                let key = schema.key_field(&tasks, field).unwrap();
                let condition = Database::key_condition(&schema, &as_member(), &key, &values).unwrap();
                let (text, params) = select_statement(&condition, Some(MAX_SNAPSHOT_ROWS + 1)).unwrap();
                let plan = explain(&text, &params);
                assert_eq!(plan.first().map(String::as_str), Some(search), "{field}, {count} values: {plan:?}");
                assert!(plan.iter().any(|step| step == "SCAN json_each VIRTUAL TABLE INDEX 1:"), "{plan:?}");
                assert!(plan.iter().any(|step| step.starts_with("CORRELATED SCALAR SUBQUERY")), "{field}: {plan:?}");
                assert!(plan.iter().any(|step| step == "SEARCH o0 USING INDEX sqlite_autoindex_dep_notes_1 (id=?)"), "{field}: {plan:?}");
                assert!(
                    !plan.iter().any(|step| step.starts_with("SCAN r") || step.starts_with("SCAN o0")),
                    "{field}, {count} values: {plan:?}"
                );
            }
        }
    }

    /// The plan of a read with an equality and an `in` of text literals (plan mail-2, Task 15): the `in` is SQL's `IN`,
    /// so the search uses both fields of the unique index (a, b). An OR of guarded equalities cannot: SQLite then searches
    /// the index of the equality alone (b, c), which can hold many more rows than the list.
    #[test]
    fn an_in_of_text_literals_searches_a_composite_index_with_the_other_equality() {
        const SCHEMA: &str = r#"{"formatVersion":7,"collections":{
            "items":{"fields":{
                "a":{"type":"text","required":true},"b":{"type":"text","required":true},"c":{"type":"text","required":true}},
                "indexes":[{"fields":["a","b"],"unique":true},{"fields":["b","c"],"unique":false}],
                "rules":{"read":{}}}}}"#;
        const DDL: &str = r#"CREATE TABLE "pl_items" ("id" TEXT PRIMARY KEY, "a" TEXT NOT NULL, "b" TEXT NOT NULL, "c" TEXT NOT NULL,
                "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
            CREATE UNIQUE INDEX "ix_pl_items:a,b" ON "pl_items" ("a", "b");
            CREATE INDEX "ix_pl_items:b,c" ON "pl_items" ("b", "c");"#;
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("pl").unwrap(), SCHEMA).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(DDL)).unwrap().unwrap();
        let rows = CollectionName::parse("pl/items").unwrap();
        let text_of = |value: &str| Box::new(Expr::Value(Scalar::Text(value.to_string())));
        for count in [100, 2, 1] {
            let values: Vec<Scalar> = (0..count).map(|index| Scalar::Text(format!("v{index}"))).collect();
            let filter = Expr::And(vec![
                Expr::Eq(Box::new(Expr::Field("b".into())), text_of("x")),
                Expr::In(Box::new(Expr::Field("a".into())), values.clone()),
            ]);
            let schema = db.schema();
            let condition =
                condition_in(&schema, &schema.collections[&rows], &Authority::Full, &rows, Some(&filter), CheckedOrder::ID).unwrap();
            let (text, params) = select_statement(&condition, Some(10)).unwrap();
            let plan = db
                .with_reader(|conn| {
                    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
                    let rows =
                        statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).map_err(storage)?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(storage)
                })
                .unwrap();
            assert_eq!(plan.first().map(String::as_str), Some("SEARCH r USING INDEX ix_pl_items:a,b (a=? AND b=?)"), "{count}: {plan:?}");
            assert!(params.ends_with(&[values, vec![Scalar::Int(10)]].concat()), "one bound value for each literal: {params:?}");
        }
    }

    /// The plans of the statements of a delta (`delta_statement` over the conditions that
    /// `query_delta_with` builds, and `TOMBSTONE_STATEMENT`): the changed rows come from the `_seq` index,
    /// also through the derived table of a masked field and with a window's range; the tombstones come
    /// from the `(collection, seq)` index. Neither reads the whole table.
    #[test]
    fn a_delta_reads_the_seq_index_and_the_tombstone_index() {
        let dir = ferrobase_testlog::private_tempdir();
        let db = Database::open(dir.path(), window_schema(), Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(WINDOW_DDL)).unwrap().unwrap();
        let name = CollectionName::parse("demo/items").unwrap();
        let explain = |text: &str, params: &[Scalar]| -> Vec<String> {
            db.with_reader(|conn| {
                let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
                let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).map_err(storage)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(storage)
            })
            .unwrap()
        };
        let masked: Expr = serde_json::from_str(r#"{"secret": {"_neq": 1}}"#).unwrap();
        let window = Window { order: vec![asc_last("title")], end: WindowEnd::Until(Scalar::Text("m".into())) };
        let schema = db.schema();
        for (filter, window) in [(None, None), (Some(&masked), None), (None, Some(&window)), (Some(&masked), Some(&window))] {
            let condition = Database::checked_condition(&schema, &as_member(), &name, filter, window).unwrap();
            let (text, params) = delta_statement(&condition, 3, MAX_DELTA_ENTRIES + 1).unwrap();
            let plan = explain(&text, &params);
            // The derived table of a masked field is flattened: SQLite reads its inner alias.
            let alias = if filter.is_some() { "m" } else { "r" };
            let search = format!("SEARCH {alias} USING INDEX ix_demo_items:_seq (_seq>?)");
            assert_eq!(plan, [search.as_str(), "USE TEMP B-TREE FOR ORDER BY"], "{filter:?} {window:?}");
        }
        let tombstones = explain(TOMBSTONE_STATEMENT, &[Scalar::Text("demo/items".into()), Scalar::Int(3), Scalar::Int(10)]);
        assert_eq!(tombstones, ["SEARCH _tombstones USING COVERING INDEX _tombstones_seq (collection=? AND seq>?)"]);
    }

    /// Only `Schema::expand_plan` makes a plan; inside the crate a plan can be built by hand, and
    /// `check_plan` still refuses one that would scan a table (a back field with no index) or whose node
    /// comes before its parent (a fault of the server, never `UnknownSegment`).
    #[test]
    fn check_plan_refuses_an_unindexed_back_field_and_a_parent_after_its_node() {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), EXPAND_SCHEMA).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(EXPAND_DDL)).unwrap().unwrap();
        let notes = CollectionName::parse("demo/notes").unwrap();
        let node = |path: &str, parent, collection: &str| crate::ExpandNode {
            path: path.into(),
            parent,
            collection: CollectionName::parse(collection).unwrap(),
            link: Link::Back { field: "note".into() },
        };
        let unindexed = ExpandPlan { nodes: vec![node("loose_via_note", None, "demo/loose")] };
        let refused = db.query_expanded(&member(), &notes, None, None, &unindexed, ExpandLimits::default()).unwrap_err();
        assert!(matches!(refused, QueryError::InvalidExpand(ExpandError::UnindexedLink { .. })), "{refused:?}");
        let backwards = ExpandPlan { nodes: vec![node("comments_via_note", Some(0), "demo/comments")] };
        let refused = db.query_expanded(&member(), &notes, None, None, &backwards, ExpandLimits::default()).unwrap_err();
        assert!(matches!(refused, QueryError::Internal(_)), "{refused:?}");
        assert_eq!(refused.code(), "storage");
    }

    /// A database of `EXPAND_SCHEMA` with the note n1 and its two comments c1 and c2; the plan of `comments_via_note`;
    /// and the root row n1.
    fn a_note_with_two_comments() -> (tempfile::TempDir, Database, CollectionName, ExpandPlan, Vec<Row>) {
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), EXPAND_SCHEMA).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(EXPAND_DDL)).unwrap().unwrap();
        let (n1, c1, c2) = (crate::test_id("n1"), crate::test_id("c1"), crate::test_id("c2"));
        let written = (n1.clone(), c1, c2);
        db.with_writer(move |conn| -> rusqlite::Result<()> {
            conn.execute(r#"INSERT INTO "demo_notes" ("id") VALUES (?)"#, [&written.0])?;
            for comment in [&written.1, &written.2] {
                conn.execute(
                    r#"INSERT INTO "demo_comments" ("id", "note", "owner", "private") VALUES (?, ?, 'o', 0)"#,
                    rusqlite::params![comment, &written.0],
                )?;
            }
            Ok(())
        })
        .unwrap()
        .unwrap();
        let notes = CollectionName::parse("demo/notes").unwrap();
        let plan = db.schema().expand_plan(&notes, &["comments_via_note".to_string()]).unwrap();
        let roots: Vec<Row> = vec![[("id".to_string(), Value::Text(n1))].into()];
        (dir, db, notes, plan, roots)
    }

    /// g123 Task 8 (owner change to ruling T8-a): a read of server code (`expand_on`) refuses a node above a bound of its
    /// limits with `ExpandTooLarge`, which names the path and the bound: `too_many_rows` for the rows of a node,
    /// `result_too_large` for the bytes. A subscription (`expand_rows`) still leaves the node out (spec section 10.4).
    #[test]
    fn a_read_of_server_code_refuses_a_node_above_a_bound_and_a_subscription_leaves_it_out() {
        let (_dir, db, notes, plan, roots) = a_note_with_two_comments();
        let schema = db.schema();
        let read = |limits: ExpandLimits| {
            db.with_reader(|conn| expand_on(conn, &schema, &Authority::Full, &notes, &roots, &plan, limits, &[])).map(|nodes| nodes.len())
        };
        let path = "comments_via_note".to_string();
        let rows = ExpandLimits { node_rows: 1, ..ExpandLimits::default() };
        let refused = read(rows);
        assert_eq!(refused, Err(QueryError::ExpandTooLarge { path: path.clone(), bound: ExpandBound::Rows(1) }));
        assert_eq!(refused.unwrap_err().code(), "too_many_rows");
        let bytes = ExpandLimits { bytes: 10, ..ExpandLimits::default() };
        let refused = read(bytes);
        assert_eq!(refused, Err(QueryError::ExpandTooLarge { path, bound: ExpandBound::Bytes(10) }));
        assert_eq!(refused.unwrap_err().code(), "result_too_large");
        assert_eq!(read(ExpandLimits::default()), Ok(1));
        for limits in [rows, bytes] {
            let left_out = db.expand_rows(&member(), &notes, &roots, &plan, None, limits).map(|nodes| nodes.len());
            assert_eq!(left_out, Ok(0), "{limits:?}");
        }
    }

    /// g123 Task 8 round 2: a read of server code refuses a back node with a parent that has more children than the cap
    /// with the catchable `too_many_rows`, which names the path, so that a list is never a part of the children. A
    /// subscription still marks the parent capped, and the client loads its children through a key subscription.
    #[test]
    fn a_read_of_server_code_refuses_a_parent_with_more_children_than_the_cap() {
        let (_dir, db, notes, plan, roots) = a_note_with_two_comments();
        let schema = db.schema();
        let limits = ExpandLimits { back_relation_rows: 1, ..ExpandLimits::default() };
        let refused = db
            .with_reader(|conn| expand_on(conn, &schema, &Authority::Full, &notes, &roots, &plan, limits, &[]))
            .map(|nodes| nodes.len())
            .map_err(|error| (error.code(), error.to_string()));
        let message =
            "the related rows of the expand path \"comments_via_note\" pass 1 children of one row; expand fewer paths or read fewer rows";
        assert_eq!(refused, Err(("too_many_rows", message.to_string())));
        let subscribed = db.expand_rows(&member(), &notes, &roots, &plan, None, limits).unwrap();
        assert_eq!(subscribed.iter().map(|node| node.capped.len()).collect::<Vec<_>>(), vec![1]);
    }

    /// Y6 (plan dav-3, fact B4): the read of `find_records_within` with the filter `and(eq(parent, P), eq(uid, U))`, as a
    /// user, searches the index on (parent, uid) and never scans the table. The statement is the one that `find_on` and
    /// `find_on_within` run (`condition_in`, `select_statement` with `LIMIT ?`). Ruling O1 (a) of plan dav-3: as in the
    /// other EXPLAIN tests of this module, the test puts `EXPLAIN QUERY PLAN` before the SQL text that the core made, with
    /// `format!`; that is test code only, and each value stays bound.
    #[test]
    fn an_and_of_two_eq_uses_the_two_column_index() {
        const SCHEMA: &str = r#"{"formatVersion":7,"collections":{"objs":{
            "fields":{
                "owner":{"type":"text","required":true},
                "parent":{"type":"text","required":true},
                "uid":{"type":"text","required":true},
                "body":{"type":"text","required":false}},
            "indexes":[{"fields":["parent","uid"],"unique":true}],
            "rules":{"read":{"owner":{"_eq":{"_user":"id"}}}}}}}"#;
        const DDL: &str = r#"CREATE TABLE "demo_objs" ("id" TEXT PRIMARY KEY, "body" TEXT, "owner" TEXT NOT NULL, "parent" TEXT NOT NULL,
                "uid" TEXT NOT NULL, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
            CREATE UNIQUE INDEX "ix_demo_objs:parent,uid" ON "demo_objs" ("parent", "uid");"#;
        let dir = ferrobase_testlog::private_tempdir();
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), SCHEMA).unwrap();
        let db = Database::open(dir.path(), schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(DDL)).unwrap().unwrap();
        let name = CollectionName::parse("demo/objs").unwrap();
        let schema = db.schema();
        let definition = Database::definition(&schema, &name).unwrap();
        let filter = serde_json::json!({ "_and": [{ "parent": { "_eq": crate::test_id("cal1") } }, { "uid": { "_eq": "event-1" } }] });
        let filter = crate::condition_from_str(&filter.to_string()).unwrap();
        definition.check_filter_for(&filter, &as_member()).unwrap();
        let condition = condition_in(&schema, definition, &as_member(), &name, Some(&filter), CheckedOrder::ID).unwrap();
        let (text, params) = select_statement(&condition, Some(50)).unwrap();
        assert!(text.ends_with(r#"ORDER BY r."id" COLLATE BINARY ASC LIMIT ?"#), "{text}");
        assert!(params.contains(&Scalar::Text("event-1".into())), "the uid is a bound value: {params:?}");
        let plan = db
            .with_reader(|conn| {
                let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {text}")).map_err(storage)?;
                let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |r| r.get::<_, String>(3)).map_err(storage)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(storage)
            })
            .unwrap();
        assert!(!plan.is_empty());
        assert!(
            plan.iter().any(|step| step.starts_with(r#"SEARCH r USING INDEX ix_demo_objs:parent,uid (parent=? AND uid=?)"#)),
            "{plan:?}"
        );
        assert!(!plan.iter().any(|step| step == "SCAN r" || step.starts_with("SCAN r ")), "{plan:?}");
    }

    /// The collection `demo/objs` of the field-list tests (lane g123): fields body (with a read rule on `uid`), owner,
    /// parent and uid.
    const OBJS_SCHEMA: &str = r#"{"formatVersion":7,"collections":{"objs":{
        "fields":{
            "owner":{"type":"text","required":true},
            "parent":{"type":"text","required":true},
            "uid":{"type":"text","required":true},
            "body":{"type":"text","required":false,"read":{"uid":{"_eq":{"_user":"id"}}}}},
        "indexes":[],
        "rules":{"read":{"owner":{"_eq":{"_user":"id"}}}}}}}"#;
    const OBJS_DDL: &str = r#"CREATE TABLE "demo_objs" ("id" TEXT PRIMARY KEY, "body" TEXT, "owner" TEXT NOT NULL, "parent" TEXT NOT NULL,
            "uid" TEXT NOT NULL, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;"#;

    /// A database in `dir` with the collection `demo/objs` and its table.
    fn objs_db(dir: &std::path::Path) -> Database {
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), OBJS_SCHEMA).unwrap();
        let db = Database::open(dir, schema, Options::default()).unwrap();
        db.with_writer(|conn| conn.execute_batch(OBJS_DDL)).unwrap().unwrap();
        db
    }

    /// g123: the statement names only the listed columns, `id` and `_version`; a filter and an order on other fields stay
    /// in WHERE and ORDER BY and are not selected.
    #[test]
    fn select_statement_names_only_the_listed_and_needed_columns() {
        let dir = ferrobase_testlog::private_tempdir();
        let db = objs_db(dir.path());
        let name = CollectionName::parse("demo/objs").unwrap();
        let schema = db.schema();
        let definition = Database::definition(&schema, &name).unwrap();
        let filter = crate::condition_from_str(&serde_json::json!({ "uid": { "_eq": "event-1" } }).to_string()).unwrap();
        let terms = [asc_last("parent")];
        let order = definition.checked_order(&terms, &Extent::All, &Authority::Full).unwrap();
        let condition = condition_in(&schema, definition, &Authority::Full, &name, Some(&filter), order).unwrap();
        let list = read_columns::field_list(&name, definition, &["owner".into()]).unwrap();
        let condition = condition.with_columns(ReadColumns::of(definition, &list, &Authority::Full, &[]));
        let (text, _) = select_statement(&condition, Some(10)).unwrap();
        let select = text.split(" FROM ").next().unwrap();
        assert_eq!(select, r#"SELECT r."id", r."owner", r."_version""#);
        assert!(text.contains(r#"r."uid""#) && text.contains(r#"ORDER BY r."parent""#), "{text}");
    }

    /// g123 (ruling R1, owner answer O5): a field list refuses a name that is not a field and a name given twice;
    /// `id` and `_version` are accepted and change nothing, and an empty list is accepted.
    #[test]
    fn a_field_list_refuses_an_unknown_name_and_a_duplicate() {
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), OBJS_SCHEMA).unwrap();
        let name = CollectionName::parse("demo/objs").unwrap();
        let definition = &schema.collections[&name];
        let list = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(ToString::to_string).collect();
            read_columns::field_list(&name, definition, &names)
        };
        let unknown = list(&["nope"]).unwrap_err();
        assert_eq!(
            unknown,
            QueryError::InvalidReadOption(ReadOptionError::UnknownField { collection: name.clone(), field: "nope".into() })
        );
        let twice = list(&["owner", "owner"]).unwrap_err();
        assert_eq!(twice, QueryError::InvalidReadOption(ReadOptionError::DuplicateField { field: "owner".into() }));
        let version_twice = list(&["_version", "_version"]).unwrap_err();
        assert_eq!(version_twice, QueryError::InvalidReadOption(ReadOptionError::DuplicateField { field: "_version".into() }));
        for refused in [unknown, twice, version_twice] {
            assert_eq!(refused.code(), "invalid_request");
        }
        for accepted in [&["id"][..], &["_version"], &[], &["id", "_version", "owner"]] {
            assert!(list(accepted).is_ok(), "{accepted:?}");
        }
        // `_version` changes nothing: the list of `_version` selects what the empty list selects.
        let empty = ReadColumns::of(definition, &list(&[]).unwrap(), &Authority::Full, &[]);
        let version = ReadColumns::of(definition, &list(&["_version"]).unwrap(), &Authority::Full, &[]);
        assert_eq!(empty.names(), ["id"]);
        assert_eq!(version.names(), empty.names());
    }

    /// g123 (ruling R7): `select_rows_within` measures only the columns that the statement selects. Two rows of 1000
    /// bytes of body: with the list `["owner"]` each row is 26 (id) + 10 (owner) + 8 (`_version`) bytes and both fit;
    /// with no list the first row alone passes the bound.
    #[test]
    fn select_rows_within_measures_only_the_selected_columns() {
        let dir = ferrobase_testlog::private_tempdir();
        let db = objs_db(dir.path());
        let ids = [crate::test_id("o1"), crate::test_id("o2")];
        let written = ids.clone();
        db.with_writer(move |conn| -> rusqlite::Result<()> {
            for (index, id) in written.iter().enumerate() {
                conn.execute(
                    r#"INSERT INTO "demo_objs" ("id", "body", "owner", "parent", "uid") VALUES (?, ?, ?, 'p', ?)"#,
                    rusqlite::params![id, "b".repeat(1000), format!("owner-000{index}"), format!("u{index}")],
                )?;
            }
            Ok(())
        })
        .unwrap()
        .unwrap();
        let name = CollectionName::parse("demo/objs").unwrap();
        let schema = db.schema();
        let definition = Database::definition(&schema, &name).unwrap();
        let condition = condition_in(&schema, definition, &Authority::Full, &name, None, CheckedOrder::ID).unwrap();
        let list = read_columns::field_list(&name, definition, &["owner".into()]).unwrap();
        let listed = condition.clone().with_columns(ReadColumns::of(definition, &list, &Authority::Full, &[]));
        let max_bytes = std::num::NonZeroU64::new(2 * (26 + 10 + 8)).unwrap();
        let read = |condition: &Condition<'_>| db.with_reader(|conn| select_rows_within(conn, &name, condition, 10, max_bytes)).unwrap();
        let within = read(&listed);
        assert_eq!(within.rows.len(), 2, "{:?}", within.rows);
        assert_eq!(within.stop, None);
        let full = read(&condition);
        assert!(full.rows.is_empty(), "{:?}", full.rows);
        assert_eq!(full.stop.map(|stop| stop.next), Some(RowId::from(ids[0].clone())));
    }

    /// g123 (rulings R4 and R6): for a user, the columns of a list also hold each field that the read rule of a listed
    /// field reads, and the link fields; a row keeps only the listed fields, `id`, `_version` and `expand`. Full
    /// authority selects no rule column, and a read with no list keeps every key.
    #[test]
    fn read_columns_select_the_rule_and_link_columns_and_strip_them() {
        let schema = Schema::from_compiled(&crate::PackageName::parse("demo").unwrap(), OBJS_SCHEMA).unwrap();
        let name = CollectionName::parse("demo/objs").unwrap();
        let definition = &schema.collections[&name];
        let list = read_columns::field_list(&name, definition, &["body".into()]).unwrap();
        let for_user = ReadColumns::of(definition, &list, &as_member(), &["parent"]);
        assert_eq!(for_user.names(), ["body", "id", "parent", "uid"]);
        let full = ReadColumns::of(definition, &list, &Authority::Full, &[]);
        assert_eq!(full.names(), ["body", "id"]);
        let mut row: Row = ["body", "id", "owner", "parent", "uid", "_version", "expand"]
            .into_iter()
            .map(|key| (key.to_string(), Value::Text("v".into())))
            .collect();
        let mut whole = row.clone();
        for_user.strip(&mut row);
        let kept: BTreeSet<&str> = row.keys().map(String::as_str).collect();
        assert_eq!(kept, BTreeSet::from(["body", "id", "_version", "expand"]));
        let all = ReadColumns::all(definition);
        assert_eq!(all.names(), ["body", "id", "owner", "parent", "uid"]);
        let before = whole.clone();
        all.strip(&mut whole);
        assert_eq!(whole, before);
    }

    /// The statistics that the growth check compares include the samples of `sqlite_stat4` (the bundled SQLite builds
    /// with `SQLITE_ENABLE_STAT4`): a change of the samples only is a changed table, so the pooled readers close.
    #[test]
    fn a_change_of_the_stat4_samples_only_is_a_changed_table() {
        let conn = crate::connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE t (a INTEGER); CREATE INDEX t_a ON t (a);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200) INSERT INTO t SELECT i % 7 FROM n;
             ANALYZE;",
        )
        .unwrap();
        let samples: i64 = conn.query_row("SELECT count(*) FROM sqlite_stat4", [], |row| row.get(0)).unwrap();
        assert!(samples > 0, "the bundled SQLite writes samples");
        let before = statistics(&conn).unwrap();
        conn.execute_batch("DELETE FROM sqlite_stat4 WHERE rowid = (SELECT min(rowid) FROM sqlite_stat4)").unwrap();
        assert_eq!(changed_tables(&before, &statistics(&conn).unwrap()), 1, "the samples of `t` changed");
    }
}
