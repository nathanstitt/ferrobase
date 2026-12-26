//! The traits between the write path and server code, and their types (spec section 8.3). This crate has no
//! JS: `ferrobase-js` implements [`HookSession`] and [`ServerCode`]. The writer thread drives a hook: it sends
//! the call with [`HookSession::call`] and serves the hook's database requests on the open transaction
//! ([`TxServer`]) until the result comes. The traits say nothing about how many runtimes there are or which
//! thread runs them.
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use crate::{
    aggregate::{AggregateQuery, AggregateSnapshot},
    authority::{Authority, CheckOperation},
    database::{CommitMark, MAX_STORED_MESSAGE, MAX_STORED_NAME, Op, QueryError, ReadShape, WriteError, capped},
    expand::ExpandPlan,
    expr::Expr,
    names::{CollectionName, PackageName, RowId},
    offboard::{OffboardCounts, OffboardInput, OffboardPhase},
    order::OrderTerm,
    raw_sql::{SqlRow, SqlScope, SqlValue},
    scalar::{Row, User},
    seat::SeatInput,
};

/// Where a write comes from: the request, the caller, and the depth of the hook chain (spec section 8.8).
#[derive(Debug, Clone, PartialEq)]
pub struct Origin {
    /// The id of the request (a client frame, a job run), for the log. It can be empty.
    pub request_id: String,
    /// The user who caused the write; `None` for server code that acts for no user.
    pub caller: Option<User>,
    /// 0 for a client write and a job; the depth of the hook plus 1 for a write that a hook makes.
    pub depth: u8,
    /// The collection of each commit of the chain of `after` hooks that led to this write, from the first; empty for a
    /// client write and a job. An `after` run has the chain of the commit that fired it plus the collection of its
    /// change, and its writes carry it, so the log of `after_hook_depth` names the exact chain (plan 2, E7).
    pub chain: Vec<crate::names::CollectionName>,
    /// The impersonation mark (part 1c, spec 21) of the write that led to this one: the client write of an
    /// impersonation session, and each write of server code that it caused (its hooks, its `after` hooks, the runs of
    /// the jobs that it enqueued). Each commit with a mark writes one row of the marks table. `None` for every other
    /// write, also a later job that the system enqueued (ruling 3 of the merge of 3a into 1c).
    pub mark: Option<CommitMark>,
    /// The kind of the actor of a write with no caller and no named actor, which its audit rows record in `actor_kind`:
    /// `system` (the default), `job` (a job or a cron run) or `cli` (the control socket). A write with a caller or with
    /// `actor` is `user`; `user` here, with neither, is recorded as `system`.
    pub kind: crate::audit::ActorKind,
    /// The user that server code names as the actor of the write (`PackageData::with_actor`, `db.withActor`): its audit
    /// rows record this user in place of the caller. The commit fails with `unknown_actor` unless `users` has an enabled,
    /// not-deleted row with this id. It changes no authority and no rule check. No client message sets it. `None` for every other
    /// write.
    pub actor: Option<crate::names::UserId>,
    /// Where the write came from, as its hooks see it (`ctx.origin`). Each place that makes an origin sets it; it is not
    /// read from `depth`, since the writes of an `after` run are one level deeper and still `Server`. It changes no
    /// authority, no rule check and no audit row.
    pub source: WriteSource,
}

impl Origin {
    /// The origin of a write of server code for `caller` (`None`: server code that acts for no user) at depth 0: no
    /// chain, no mark, the kind `system`, no named actor and the source [`WriteSource::Server`]. A client batch uses
    /// [`Origin::client`].
    #[must_use]
    pub fn new(request_id: String, caller: Option<User>) -> Origin {
        Origin {
            request_id,
            caller,
            depth: 0,
            chain: Vec::new(),
            mark: None,
            kind: crate::audit::ActorKind::System,
            actor: None,
            source: WriteSource::Server,
        }
    }

    /// The origin of a client batch of `user` at depth 0 (the sync write path): as [`Origin::new`] with the source
    /// [`WriteSource::Client`]. Only the write path of a client batch makes it.
    #[must_use]
    pub fn client(request_id: String, user: User) -> Origin {
        Origin { source: WriteSource::Client, ..Origin::new(request_id, Some(user)) }
    }
}

/// Where a write came from, as its hooks see it (`ctx.origin`): a client batch, server code, or a hook inside the
/// transaction of another write. The JS runtime refuses a call whose source it does not know (fail closed), so a new
/// variant cannot reach a hook as a wrong claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteSource {
    /// A client batch at depth 0 (the sync write path).
    Client,
    /// A write of server code at depth 0 (a route, an RPC, a job, a cron run, a seed, a migration, the CLI, a registry,
    /// a listener, a channel), and each write of an `after` run, which is a new transaction.
    Server,
    /// A write that a guard, a `before` or a `beforeCommit` hook makes inside the transaction of another write, whatever
    /// that write was.
    Hook,
    /// The commit of a user delete (the offboard write), as its `after` hooks see it, for each row of that commit: the
    /// users row, each reassigned row, each write of the offboard hooks and of their nested hooks, and each removed group
    /// membership. Only `Database::offboard_write*` makes it, for the commit event only. The
    /// writes of such an `after` run are `Server`, as for any run.
    Offboard,
}

/// The operation of a record write, as a hook registration names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation {
    /// An insert.
    Create,
    /// An update.
    Update,
    /// A delete.
    Delete,
}

impl Operation {
    /// The name of the operation in server code: `create`, `update` or `delete`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Create => "create",
            Operation::Update => "update",
            Operation::Delete => "delete",
        }
    }

    /// The operation of `op`.
    #[must_use]
    pub fn of(op: &Op) -> Operation {
        match op {
            Op::Insert { .. } => Operation::Create,
            Op::Update { .. } => Operation::Update,
            Op::Delete { .. } => Operation::Delete,
        }
    }
}

/// The kinds of hook that run inside the transaction of a write, or before it (a guard).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// A guard (spec section 9.1).
    Guard,
    /// A `before` hook (spec section 9.2).
    Before,
    /// A `beforeCommit` hook (spec section 9.3).
    BeforeCommit,
    /// The offboard hook of a package (`hooks.offboard`), in the transaction of a user delete.
    Offboard,
    /// A seat hook (`hooks.beforeSeat`): it runs before an op that gives a `users` row a seat, and can only refuse
    /// (`crate::seat`).
    Seat,
}

impl HookKind {
    /// The name of the kind: `guard`, `before`, `before_commit`, `offboard` or `seat`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            HookKind::Guard => "guard",
            HookKind::Before => "before",
            HookKind::BeforeCommit => "before_commit",
            HookKind::Offboard => "offboard",
            HookKind::Seat => "seat",
        }
    }
}

/// The registrations of a bundle that the write path needs: the index of each function, in registration order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookTable {
    /// The guards of each collection and operation.
    pub guard: BTreeMap<(CollectionName, Operation), Vec<usize>>,
    /// The `before` hooks of each collection and operation.
    pub before: BTreeMap<(CollectionName, Operation), Vec<usize>>,
    /// The `beforeCommit` hooks, in registration order, each with its collection.
    pub before_commit: Vec<(usize, CollectionName)>,
    /// The `after` hooks of each collection and operation. The write path does not run them (they run after the commit).
    pub after: BTreeMap<(CollectionName, Operation), Vec<usize>>,
    /// The offboard hook of each package that registered one (`hooks.offboard`, at most one for each package).
    pub offboard: BTreeMap<PackageName, usize>,
    /// The `before` offboard hook of each package that registered one (`hooks.offboard.before`, at most one for each
    /// package): it runs before the core reassign.
    pub offboard_before: BTreeMap<PackageName, usize>,
    /// The seat hooks, in registration order (`crate::seat`): each runs before an op that gives a `users` row a seat.
    pub seat: Vec<usize>,
}

/// One record that a transaction changed, as a `beforeCommit` hook gets it.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordChange {
    /// What happened to the record in the transaction as a whole.
    pub operation: Operation,
    /// The id of the record.
    pub id: RowId,
    /// The record after the transaction; `None` for a delete.
    pub record: Option<Row>,
    /// The record before the transaction; `None` for a create.
    pub old: Option<Row>,
}

/// How a write ran, as its hooks see it (`ctx.authority`). It is not the user of the context: a write of full authority
/// keeps its caller as `user` (a route's `ctx.admin.db`), and an op of `tx.as(user)` has `User` with the caller of
/// its origin as `user`, not the user of `as`. The JS runtime refuses a call whose authority it does not know (fail
/// closed), so a new variant cannot reach a hook as a wrong claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HookAuthority {
    /// The rules of a user ran for the write (`Authority::User`).
    User,
    /// No rule ran for the write (`Authority::Full`).
    Full,
}

impl HookAuthority {
    /// The authority of a write of `authority`.
    #[must_use]
    pub fn of(authority: &crate::authority::Authority) -> HookAuthority {
        match authority {
            crate::authority::Authority::Full => HookAuthority::Full,
            crate::authority::Authority::User(_) => HookAuthority::User,
        }
    }
}

/// The input of one hook call.
#[derive(Debug, Clone, PartialEq)]
pub enum HookInput {
    /// A guard: the user, the values that the write sends (none for a delete), and `old` (the batch rule below).
    Guard {
        /// The user of the write.
        user: User,
        /// For a create: the record as sent; for an update: the fields to set; for a delete: `None`.
        values: Option<Row>,
        /// For an update and a delete: the row as the earlier ops of the same batch on that id left it (their sent
        /// values); for the first op on an id, the stored row as the user reads it. `None` for no row, for a row that
        /// the user cannot read, and after an earlier delete (`Database::guard_read`).
        old: Option<Row>,
    },
    /// A `before` hook: the record (as the hook before it left it) and the stored record of an update.
    Before {
        /// The record to store; for a delete, the stored record.
        record: Row,
        /// For an update: the stored record.
        old: Option<Row>,
    },
    /// A `beforeCommit` hook: the changes of its collection so far.
    BeforeCommit {
        /// One entry for each changed record.
        changes: Vec<RecordChange>,
    },
    /// An offboard hook of a user delete.
    Offboard {
        /// The phase of the hook.
        phase: OffboardPhase,
        /// The leaver, the new owner, the actor, the options and the marks of the delete. Boxed: it is much larger than
        /// the input of the other kinds.
        input: Box<OffboardInput>,
    },
    /// A seat hook: the kind, the row after and before the op, the actor and the counts of the live rows.
    Seat(Box<SeatInput>),
}

/// One hook call that the writer sends to a session.
#[derive(Debug, Clone, PartialEq)]
pub struct HookCall {
    /// The kind of the hook.
    pub kind: HookKind,
    /// The index of the function in the bundle's registrations.
    pub index: usize,
    /// The collection of the registration.
    pub collection: CollectionName,
    /// The operation of the registration; `None` for a `beforeCommit` hook and an offboard hook.
    pub operation: Option<Operation>,
    /// The input of the call.
    pub input: HookInput,
    /// The origin of the write that runs the hook.
    pub origin: Origin,
    /// How the write ran: for a guard `User`; for a `before` hook and a seat hook the authority of its op; for a
    /// `beforeCommit` hook the authority of the write or the explicit transaction at depth 0 that began the transaction.
    pub authority: HookAuthority,
}

/// What a hook gave back.
#[derive(Debug, Clone, PartialEq)]
pub enum HookReply {
    /// A guard, a delete hook, a beforeCommit hook.
    Done,
    /// The record as a create or update hook left it.
    Record(Row),
    /// The counts that an offboard hook returned (ruling C2); an offboard hook that returned nothing answers `Done`.
    Counts(OffboardCounts),
}

/// A limit of hook time (spec sections 8.7 and 8.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// The `before` hooks of one op, together.
    Record,
    /// The `beforeCommit` hooks of one collection in one transaction, together.
    Commit,
    /// All `before` and `beforeCommit` hooks of one transaction.
    Transaction,
    /// The limit of `db.transaction`: the CPU time of the transaction, and the wall end of the raw statements and the
    /// reads that take this limit.
    DbTransaction,
    /// The wall backstop of `db.transaction`: how long one transaction can hold the single writer.
    DbTransactionWall,
    /// The guards of one op, together.
    Guard,
    /// The guards of one batch, together.
    GuardBatch,
    /// The seat hooks of one op, together (`crate::seat`): the duration and the CPU budget of the record limit.
    Seat,
    /// The wall limit for hooks: the wall time of all outermost hook calls of one transaction, together. The backstop of
    /// the limits that count CPU time, so that a hook that blocks or waits still ends.
    HookWall,
    /// The work of one statement of a read as a user (`timeoutMs`): its prepare and the steps of all its batches, not
    /// the wait between two batches.
    ReadStatement,
}

impl Limit {
    /// The name of the limit, for the log: `record`, `commit`, `transaction`, `db_transaction`, `db_transaction_wall`,
    /// `guard`, `guard_batch`, `seat`, `hook_wall` or `read_statement`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Limit::Record => "record",
            Limit::Commit => "commit",
            Limit::Transaction => "transaction",
            Limit::DbTransaction => "db_transaction",
            Limit::DbTransactionWall => "db_transaction_wall",
            Limit::Guard => "guard",
            Limit::GuardBatch => "guard_batch",
            Limit::Seat => "seat",
            Limit::HookWall => "hook_wall",
            Limit::ReadStatement => "read_statement",
        }
    }
}

/// The kind of operation that a limit ended: the message of `hook_timeout` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// A read that is no part of a write: a read as a user, or a read request of an explicit transaction.
    Read,
    /// A write, its hooks and guards, and each request that can change data.
    Write,
}

impl std::fmt::Display for OpKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            OpKind::Read => "read",
            OpKind::Write => "write",
        })
    }
}

/// Which end of a [`HookDeadline`] ended a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutKind {
    /// The CPU budget of the call was used up.
    Cpu,
    /// The wall end of the call came.
    Wall,
}

/// The ends of one hook call. The call ends at the first of the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookDeadline {
    /// The CPU time that the call can use (spec section 8.7: its turns and nested calls on the runtime thread, and the
    /// serves of its database requests on the writer thread). `None`: the call has no CPU budget, only the wall end.
    pub cpu: Option<Duration>,
    /// The wall end: on the real clock, or on the clock of the timer when the timer is held (`HookTimer::held`).
    pub wall: Instant,
}

/// The result of one hook call and the CPU time that it used.
#[derive(Debug, Clone, PartialEq)]
pub struct HookOutcome {
    /// What the hook gave back, or why it failed.
    pub reply: Result<HookReply, HookError>,
    /// The CPU time of the call, its nested calls included; each serve of a database request counts once.
    pub cpu: Duration,
}

/// Why a hook call failed.
#[derive(Debug, Clone, PartialEq)]
pub enum HookError {
    /// `throw reject(code, message, { field })`: `reason` is the app's code.
    Rejected {
        /// The app's code, in `snake_case`.
        reason: String,
        /// The app's message.
        message: String,
        /// The field at fault, when one is.
        field: Option<String>,
    },
    /// An uncaught forbidden error.
    Denied,
    /// An uncaught `invalid_row` error: a value of the hook that cannot cross to the data core (the strict writer of a
    /// record), or the error of a database call that the hook did not catch.
    InvalidRow {
        /// The field at fault, when one is.
        field: Option<String>,
        /// The message.
        message: String,
    },
    /// An uncaught `row_too_large` error of a database call: the write of the hook's row is above the store limit.
    RowTooLarge {
        /// The largest field of that row, when one is known.
        field: Option<String>,
    },
    /// Any other throw with no stack, or a wrong return value. The text is for the log only.
    Failed(String),
    /// Any other throw of a value with a stack. The texts are for the log only: the log event of the failure has the
    /// stack in its field `stack` (spec 12.3).
    Threw {
        /// The message of the thrown value.
        message: String,
        /// Its stack, mapped to the source of the server code.
        stack: String,
    },
    /// The runtime reached its memory limit.
    OutOfMemory,
    /// An end of the call passed: its CPU budget or its wall end.
    Timeout(TimeoutKind),
}

impl HookError {
    /// The message and the stack of a `Threw`, for the log event of the failure.
    #[must_use]
    pub fn thrown(&self) -> Option<(String, String)> {
        match self {
            HookError::Threw { message, stack } => Some((message.clone(), stack.clone())),
            _ => None,
        }
    }
}

/// The wall backstop of a call limit, in call limits (ruling 14 of g88): the limit counts the CPU time of the call's own
/// turns, and a call that waits off the CPU ends at this many limits of wall time.
const CALL_BACKSTOP_LIMITS: u32 = 3;

/// The wall backstop of the call limit `limit`: three limits, or `Duration::MAX` when that does not fit. It is the
/// default of `serverCode.callWallLimitMs` (ruling 16 of g88), of the backstop of a listener call and of a registry
/// call. The core and the router read this one rule.
#[must_use]
pub const fn call_backstop(limit: Duration) -> Duration {
    limit.saturating_mul(CALL_BACKSTOP_LIMITS)
}

/// The default of the wall limit for hooks (`serverCode.hookWallLimitMs`) for the transaction limit for hooks
/// `transaction`: the same value, so that the worst hold of the writer does not grow (ruling 5 of lane
/// hook-limit-cpu). The core and the router read this one rule.
#[must_use]
pub fn hook_wall_default(transaction: Duration) -> Duration {
    transaction
}

/// The smallest default of the wall backstop of `db.transaction`.
const TRANSACTION_WALL: Duration = Duration::from_secs(3);

/// The default of the wall backstop of `db.transaction` (`serverCode.transactionWallLimitMs`) for the transaction limit
/// `limit`: 3 s, or the limit when that is longer, so that a raised limit never gets a backstop below it (which the
/// core refuses). The core and the router read this one rule.
#[must_use]
pub fn transaction_wall_default(limit: Duration) -> Duration {
    TRANSACTION_WALL.max(limit)
}

/// The time limits of hooks and the hook depth (spec section 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookLimits {
    /// The `before` hooks of one op, together (the record limit).
    pub record: Duration,
    /// The `beforeCommit` hooks of one collection in one transaction, together (the commit limit).
    pub commit: Duration,
    /// The CPU time of all `before` and `beforeCommit` hooks of one transaction (the transaction limit for hooks).
    pub transaction: Duration,
    /// The wall time of all outermost `before` and `beforeCommit` hooks of one transaction (the wall limit for hooks):
    /// the backstop of the limits that count CPU time.
    pub wall: Duration,
    /// The limit of `db.transaction`: the CPU time of the writer thread from "begun" to the commit, and of the JS turns
    /// of the call that holds the transaction. Also the wall time of a raw statement and of a read that take it.
    pub db_transaction: Duration,
    /// The wall backstop of one `db.transaction`, from "begun" to the commit: how long it can hold the single writer.
    /// Read it with [`HookLimits::transaction_wall`].
    pub db_transaction_wall: Duration,
    /// The guards of one op, together.
    pub guard: Duration,
    /// The deepest hook chain: a write at a greater depth fails.
    pub depth: u8,
    /// The default work budget of one statement of a read as a user (`timeoutMs`, 1 to 30,000 ms): its prepare and the
    /// steps of all its batches, not the wait between two batches.
    pub read_statement: Duration,
    /// The longest `holdMs` of a read as a user: the most time that it holds its snapshot (`--read-hold-max-ms`).
    pub read_hold_max: Duration,
}

impl Default for HookLimits {
    fn default() -> Self {
        HookLimits {
            record: Duration::from_millis(100),
            commit: Duration::from_millis(100),
            transaction: Duration::from_secs(5),
            wall: Duration::from_secs(5),
            db_transaction: Duration::from_secs(1),
            db_transaction_wall: TRANSACTION_WALL,
            guard: Duration::from_millis(100),
            depth: 8,
            read_statement: crate::user_read::MAX_READ_TIMEOUT,
            read_hold_max: Duration::from_secs(600),
        }
    }
}

impl HookLimits {
    /// The wall backstop of `db.transaction` that the writer and the pool use: never below the limit itself.
    #[must_use]
    pub fn transaction_wall(&self) -> Duration {
        self.db_transaction_wall.max(self.db_transaction)
    }
}

/// The error of a database call of server code, as JS gets it.
#[derive(Debug, Clone, PartialEq)]
pub struct DbError {
    /// The code (`WriteError::code`, `QueryError::code`).
    pub code: &'static str,
    /// The message. For a server error it is fixed text, with no detail of the cause.
    pub message: String,
    /// The field at fault, when one is.
    pub field: Option<String>,
    /// The app's code of a rejection.
    pub reason: Option<String>,
}

impl From<&WriteError> for DbError {
    /// For `hook_timeout`, `reason` is the limit that ended (`Limit::as_str`), so that server code can tell the
    /// limit of `db.transaction` from a hook limit. A client gets the same name in the `reason` of its write error.
    fn from(error: &WriteError) -> DbError {
        DbError {
            code: error.code(),
            message: error.to_string(),
            field: error.field().map(str::to_string),
            reason: error.reason().map(str::to_string),
        }
    }
}

impl From<&QueryError> for DbError {
    fn from(error: &QueryError) -> DbError {
        DbError { code: error.code(), message: error.to_string(), field: None, reason: None }
    }
}

/// The commit of the transaction of a job run: its key, and the JSON text of the result of its callback, which the key
/// stores as its answer (spec 11.4).
#[derive(Debug, Clone, PartialEq)]
pub struct JobCommit {
    /// The key of the transaction.
    pub key: crate::write_key::JobWriteKey,
    /// The JSON text of the result of the callback (`null` for none).
    pub result: String,
}

/// A database request of a hook, served on the open transaction.
#[derive(Debug, Clone, PartialEq)]
pub enum TxRequest {
    /// `db.get`: the record, as `authority` sees it.
    Get {
        /// Who reads.
        authority: Authority,
        /// The collection.
        collection: CollectionName,
        /// The id of the record.
        id: RowId,
        /// The fields of the record, with `id` and `_version`; `None`: every field.
        fields: Option<Vec<String>>,
        /// The memory limit of the server code call that reads: the stored bytes of the record are at most a quarter of
        /// it, else `result_too_large` (owner answer O3). `None`: no bound.
        memory_bytes: Option<std::num::NonZeroU64>,
    },
    /// `db.find`: the records that match, as `authority` sees them.
    Find {
        /// Who reads.
        authority: Authority,
        /// The collection.
        collection: CollectionName,
        /// The filter.
        filter: Option<Expr>,
        /// The order: 0 to 3 terms; the id comes last.
        order: Vec<OrderTerm>,
        /// The most records.
        limit: Option<usize>,
        /// The related records to give with each record, under its key `expand`; the answer is still [`TxReply::Records`].
        expand: Option<ExpandPlan>,
        /// The fields of the records and of the related records, and the byte bound. Each path of `shape.expand_fields`
        /// is a node of `expand`.
        shape: ReadShape,
    },
    /// `db.aggregate`: the groups of an aggregate of `collection`, as `authority` sees its rows. The answer is
    /// [`TxReply::Groups`].
    Aggregate {
        /// Who reads.
        authority: Authority,
        /// The collection.
        collection: CollectionName,
        /// The filter.
        filter: Option<Expr>,
        /// The group fields and the measures.
        query: AggregateQuery,
    },
    /// A record write (`db.create`, `db.update`, `db.delete`, `db.batch`): the ops in order, all or none.
    Write {
        /// Who writes. With a user, the guards of each op run in the transaction, and the rules apply.
        authority: Authority,
        /// The ops.
        ops: Vec<Op>,
        /// True when the answer has the stored record of each insert and update (`db.create`, `db.update`). A
        /// `db.batch` reads none, so that a write beside large rows does not hold them all in the call.
        records: bool,
    },
    /// `can` and `authorize`: whether the rules let `user` do `operation`.
    Check {
        /// The user.
        user: User,
        /// The operation.
        operation: CheckOperation,
        /// The collection.
        collection: CollectionName,
        /// The record (for `Create` the candidate; else only its id is used).
        record: Row,
        /// For `Update`: the changed fields.
        set: Option<Row>,
    },
    /// `sql`: one raw statement of server code with full authority, under the authorizer (spec section 6.5). It runs
    /// in a savepoint: a refused or failed statement leaves nothing, and the transaction goes on. A guard gets
    /// `unavailable_here`.
    Sql {
        /// The SQL text: the constant parts of the app's template, joined with `?` markers.
        text: String,
        /// The value of each `?` marker, in order.
        params: Vec<SqlValue>,
        /// The package of the statement and what it can address; `None` for a statement that is no code of a package (a
        /// test, a tool).
        scope: Option<SqlScope>,
    },
    /// `jobs.enqueue` (spec 11.2): the job is a row of `_jobs` in the transaction, and exists exactly when it commits.
    /// The answer is [`TxReply::Enqueued`]. A guard gets `unavailable_here`.
    Enqueue(crate::jobs::NewJob),
    /// One KV operation (ruling 20): a set or a delete is a row of `_kv` in the transaction, and a counted limit hit is a
    /// count in `_kv_limits`; each exists exactly when the transaction commits. The answer is [`TxReply::Kv`]. A guard
    /// gets `unavailable_here`.
    Kv(crate::kv::KvOp),
    /// `seed.owned` (ruling 26): whether the row is in `_seeded` for (`package`, `env`). The answer is
    /// [`TxReply::Allowed`]. A guard gets `unavailable_here`.
    SeedOwned {
        /// The package of the seed.
        package: PackageName,
        /// The environment of the run.
        env: String,
        /// The collection of the row.
        collection: CollectionName,
        /// The id of the row.
        id: RowId,
    },
    /// `seed.mark` (ruling 26): puts the row in `_seeded` for (`package`, `env`) with the run `run`, in the open
    /// transaction. The answer is [`TxReply::Done`]. A guard gets `unavailable_here`.
    SeedMark {
        /// The package of the seed.
        package: PackageName,
        /// The environment of the run.
        env: String,
        /// The collection of the row.
        collection: CollectionName,
        /// The id of the row.
        id: RowId,
        /// The number of the run in `_seed_runs`.
        run: i64,
    },
    /// One Yjs batch in the open transaction (ruling 14): it is checked and appended as `Database::yjs_append` does, and
    /// commits with the transaction (one commit sequence with its row writes); a rollback leaves none of it. The answer is
    /// [`TxReply::YjsAppended`]. A guard gets `unavailable_here`.
    YjsAppend(crate::yjs::AppendBatch),
    /// The stored parts of the document of `target` as the open transaction sees them (its own rows and appends too), for
    /// an append or a version of the same transaction. With a `user`, the user must pass the update rule of the row. The
    /// answer is [`TxReply::YjsLoaded`]; a guard gets `unavailable_here`.
    YjsLoad {
        /// The field of the row.
        target: crate::yjs::DocTarget,
        /// The caller; `None` for full authority.
        user: Option<crate::scalar::User>,
    },
    /// A version of a document with its full state, in the open transaction. The answer is [`TxReply::Done`]. A guard
    /// gets `unavailable_here`.
    YjsVersion(Box<NewVersion>),
    /// The state of a version of a document as the open transaction sees it (its own versions too). The answer is
    /// [`TxReply::YjsVersionState`]; a guard gets `unavailable_here`.
    YjsVersionState {
        /// The document.
        document: crate::yjs::DocumentId,
        /// The id of the version.
        id: String,
    },
    /// The end of a build hook (`hooks.build`): sets the done-mark of `package` at `build_id` in the open transaction, so
    /// the mark and the work of the hook commit together. The answer is [`TxReply::Done`]. A guard gets
    /// `unavailable_here`; only the call of a build hook makes it.
    BuildDone {
        /// The package of the hook.
        package: PackageName,
        /// The build whose hook ran.
        build_id: String,
    },
    /// `tx.audit.event` (design `docs/specs/2026-12-22-audit-core-design.md`, section 12): the event joins the commit of
    /// the explicit transaction, and its row is written with that commit, or not at all. The answer is [`TxReply::Done`];
    /// a bad collection and more events than one commit holds get `audit_event`, and the transaction goes on. A hook and a
    /// guard get `unavailable_here`.
    AuditEvent(crate::audit::AuditEvent),
    /// Ends an explicit transaction ([`crate::TxHandle`]) with its commit: the answer is [`TxReply::Committed`] after
    /// the commit and its publish. The commit survives a crash of the process; a power loss can lose it (spec section
    /// 8.10). A hook gets `unavailable_here`: it cannot end the transaction of its write.
    Commit {
        /// The key of the transaction of a job run (plan 2, Task 2B), with the result of its callback: the key is looked
        /// up at the commit too (the primitive looks it up at the begin first). A stored key rolls the transaction back
        /// and answers `Committed` with the stored number; else the key and the result are stored with the commit.
        /// `None` for a transaction with no key.
        key: Option<JobCommit>,
    },
    /// Ends an explicit transaction with a rollback: the answer is [`TxReply::Done`]. A hook gets `unavailable_here`.
    Rollback,
    /// A record write of the transaction of a job run again, with the creates of an id of the run whose row an earlier
    /// run made: the hash of the key is of `write` as the code sent it, and then each of those creates updates its row.
    JobWrite {
        /// The `Write`.
        write: Box<TxRequest>,
        /// The places of those creates in its ops.
        as_updates: Vec<usize>,
    },
    /// The first request of the transaction of a job run at an order number (G130): the writer keeps the hash of each
    /// write and of the authority of each read for its key. When the key is stored (a run again), a delete that the
    /// first run made of a row that is gone does nothing. The answer is [`TxReply::Allowed`]: true for a run again, also for a key that the commit replaces.
    JobBegin {
        /// The key of the transaction.
        key: crate::write_key::JobWriteKey,
    },
    /// Before the commit of such a transaction: compares its writes with the stored key. The answer is
    /// [`TxReply::JobChecked`].
    JobCheck {
        /// The key of the transaction.
        key: crate::write_key::JobWriteKey,
    },
}

/// What the key of a `db.transaction` of a job run says about the writes of its run again (G130).
#[derive(Debug, Clone, PartialEq)]
pub enum JobChecked {
    /// The key is not stored: commit with it.
    New,
    /// The stored transaction wrote nothing: commit, and replace its key.
    Fresh,
    /// The same hash is stored: roll back. The answer is the stored JSON text of the result of the callback.
    Same(String),
    /// The same hash is stored with a refusal: roll back and give it.
    Refused(DbError),
    /// Another hash is stored: the run diverged. Commit, and replace the key.
    Differs,
}

impl TxRequest {
    /// The kind of the request. A raw statement can change data, so it counts as a write.
    #[must_use]
    pub fn op_kind(&self) -> OpKind {
        match self {
            TxRequest::Get { .. }
            | TxRequest::Find { .. }
            | TxRequest::Aggregate { .. }
            | TxRequest::Check { .. }
            | TxRequest::SeedOwned { .. }
            | TxRequest::JobBegin { .. }
            | TxRequest::JobCheck { .. }
            | TxRequest::YjsLoad { .. }
            | TxRequest::YjsVersionState { .. } => OpKind::Read,
            TxRequest::Kv(op) if !op.writes() => OpKind::Read,
            TxRequest::Write { .. }
            | TxRequest::JobWrite { .. }
            | TxRequest::Sql { .. }
            | TxRequest::Enqueue(_)
            | TxRequest::Kv(_)
            | TxRequest::SeedMark { .. }
            | TxRequest::BuildDone { .. }
            | TxRequest::AuditEvent(_)
            | TxRequest::YjsAppend(_)
            | TxRequest::YjsVersion(_)
            | TxRequest::Commit { .. }
            | TxRequest::Rollback => OpKind::Write,
        }
    }
}

/// The version of [`TxRequest::YjsVersion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVersion {
    /// The document.
    pub document: crate::yjs::DocumentId,
    /// The row of the version.
    pub row: crate::yjs::VersionRow,
    /// The full state.
    pub state: Vec<u8>,
}

/// The answer to a [`TxRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum TxReply {
    /// The answer of `Get`.
    Record(Option<Row>),
    /// The answer of `Find`.
    Records(Vec<Row>),
    /// The answer of `Aggregate`.
    Groups(AggregateSnapshot),
    /// The stored record of each insert and update, in op order.
    Written(Vec<Row>),
    /// The answer of `Check`.
    Allowed(bool),
    /// The answer of `Sql`: the result rows, keyed by column name (empty for a statement with no result).
    SqlRows(Vec<SqlRow>),
    /// A request with no result.
    Done,
    /// The answer of `Enqueue`: the id of the job, or of the waiting job with the same name and key.
    Enqueued(String),
    /// The answer of `Kv`.
    Kv(crate::kv::KvAnswer),
    /// The answer of `YjsAppend`: the outcome of the batch.
    YjsAppended(crate::yjs::Appended),
    /// The answer of `YjsLoad`.
    YjsLoaded(Box<crate::yjs::Loaded>),
    /// The answer of `YjsVersionState`.
    YjsVersionState(Vec<u8>),
    /// The answer of `Commit`: the sequence number of the commit. A transaction with no change makes no commit (as
    /// an empty batch): no new number, no stamp and no `on_commit`; the answer is then the current number. The commit
    /// survives a crash of the process; a power loss can lose it (spec section 8.10).
    Committed(u64),
    /// The answer of `JobCheck`.
    JobChecked(JobChecked),
    /// The request failed.
    Failed(DbError),
}

/// What the writer does for a database request of a hook, on the open transaction.
pub trait TxServer {
    /// Serves one request. `session` is the session of the hook that asks: a write of the request runs its
    /// hooks through it, one level deeper.
    fn serve(&mut self, request: TxRequest, session: &mut dyn HookSession) -> TxReply;
}

/// The runtime of one write, held for its transaction.
pub trait HookSession: Send {
    /// The registrations of the bundle of the session.
    fn table(&self) -> &HookTable;

    /// Runs one hook and returns its result and the CPU time that it used. While the hook runs, each database request of
    /// it goes to `tx.serve(request, self)`. When the call used up `deadline.cpu`, or at `deadline.wall`, the reply is
    /// `HookError::Timeout` of that kind; the call does not wait for the hook to stop. The reply is the hook's refusal
    /// or failure, the memory limit, or an end of the deadline when the hook did not give a result.
    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: HookDeadline) -> HookOutcome;
}

/// No runtime was free in time (spec section 7.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy;

/// What the sync server and the binary hold: the server code of the app.
pub trait ServerCode: Send + Sync {
    /// The after-append triggers of the `yjs` fields (spec 15.3); none with no server code.
    fn yjs_triggers(&self) -> Vec<crate::yjs::YjsTrigger> {
        Vec::new()
    }

    /// A session for the batch when it can need one (a collection of `ops` has a guard or a `before` hook, or the
    /// bundle has a `beforeCommit` hook); `None` when it cannot.
    ///
    /// # Errors
    ///
    /// [`Busy`] when no runtime is free in time.
    fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy>;

    /// Runs the guards of `ops` before the transaction (spec section 9.1). `old` holds the `old` record of each op, from
    /// `Database::guard_read` for `user`: `None` for an insert; the row after the earlier ops of the batch on the same id;
    /// for the first op on an id the stored row (`None` for a row that does not exist and for a row that `user` cannot
    /// read).
    /// `origin` is the origin of the write: its request id names the batch whose hooks the guards are (spec 12.2, item
    /// 3), and its source is the `origin` of the guards' contexts.
    ///
    /// # Errors
    ///
    /// The refusal of a guard, as the write's error.
    fn guard(&self, session: &mut dyn HookSession, user: &User, origin: &Origin, ops: &[Op], old: &[Option<Row>])
    -> Result<(), WriteError>;

    /// The server code of one write and the generation of the writer that it belongs to
    /// ([`crate::Database::write_generation`]), read one time for the write (I1 of the review of Task 12 of plan 4c): the
    /// hub runs the session and the guards of the write on it, and the writer refuses the write with `server_busy` when
    /// its generation changed since. `None` (the default): this value is the server code, and the write has no check.
    fn pinned(&self) -> Option<(std::sync::Arc<dyn ServerCode>, u64)> {
        None
    }

    /// A session for the offboard hooks of a user delete, when a package of the server code has one; `None` (the
    /// default) when none has.
    ///
    /// # Errors
    ///
    /// [`Busy`] when no runtime is free in time.
    fn offboard_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        Ok(None)
    }

    /// A session for the seat hooks of a write that has no session of its own (a system write, a plain
    /// `Database::write`, a write of a Rust package with no session): the data layer asks for it before the write goes to
    /// the writer, and only when an op of the write is an insert or update of `users` (`crate::seat`). `None` (the
    /// default) when the server code has no seat hook.
    ///
    /// # Errors
    ///
    /// [`Busy`] when no runtime is free in time: a seat-granting op of the write is then refused with `seat_check_failed`.
    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        Ok(None)
    }
}

/// No server code: no session, no guard.
pub struct NoServerCode;

impl ServerCode for NoServerCode {
    fn session(&self, _ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        Ok(None)
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        _user: &User,
        _origin: &Origin,
        _ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        Ok(())
    }
}

/// The result of a write: the commit's number, and the stored record of each insert and update in op order.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    /// The sequence number of the commit (for a replayed key: the stored number).
    pub seq: u64,
    /// The stored record of each insert and update, in op order. For a replayed job key: the records as they were at
    /// the commit, which the key stores. Empty for a replayed client key (the key stores only the number, so a repeat
    /// gets the number and no records) and for an empty batch.
    pub records: Vec<Row>,
}

/// The `WriteError` of a failed hook call of `collection`. `cpu` is the limit of the CPU budget of the call, and `wall`
/// the limit of its wall end: a time-out names the one of its kind. The write path and the guards of a client batch
/// (`ServerCode::guard`) use this one map.
#[must_use]
pub fn write_error(error: HookError, (cpu, wall): (Limit, Limit), collection: &CollectionName) -> WriteError {
    match error {
        HookError::InvalidRow { field, message } => WriteError::InvalidRow {
            collection: collection.clone(),
            message: capped(&message, MAX_STORED_MESSAGE).to_string(),
            field: field.map(|field| capped(&field, MAX_STORED_NAME).to_string()),
        },
        // The same caps as the stored refusal, so that a repeat of a keyed write gets the same answer.
        HookError::Rejected { reason, message, field } => WriteError::Rejected {
            reason: capped(&reason, MAX_STORED_NAME).to_string(),
            message: capped(&message, MAX_STORED_MESSAGE).to_string(),
            field: field.map(|field| capped(&field, MAX_STORED_NAME).to_string()),
        },
        HookError::Denied => WriteError::Forbidden,
        HookError::RowTooLarge { field } => WriteError::RowTooLarge {
            collection: collection.clone(),
            field: field.map(|field| capped(&field, MAX_STORED_NAME).to_string()),
        },
        HookError::Failed(text) => WriteError::ServerError(text),
        HookError::Threw { message, stack } => WriteError::ServerError(format!("{message}\n{stack}")),
        HookError::OutOfMemory => WriteError::ServerError("out of memory".into()),
        HookError::Timeout(TimeoutKind::Cpu) => WriteError::HookTimeout { limit: cpu, op: OpKind::Write },
        HookError::Timeout(TimeoutKind::Wall) => WriteError::HookTimeout { limit: wall, op: OpKind::Write },
    }
}
