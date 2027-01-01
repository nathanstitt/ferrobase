//! The data layer of Ferrobase: the schema and its access rules, the expression tree for rules and
//! filters, the row rules that can also read another collection (`exists`), and a SQLite database with one writer thread and a change feed.
//!
//! A server reads each package's compiled schema with [`Schema::from_compiled`], merges them, opens a
//! [`Database`] with the merged [`Schema`], runs the migrations and checks the tables through
//! [`Database::with_writer`] (the runner is in `ferrobase-migrate`), then queries with [`Database::query`] (or [`Database::query_ordered`] for an ordered window, [`Database::query_delta`] for what changed after a sequence number, and [`Database::query_aggregate`] for the groups of an aggregate, [`Database::query_expanded`] for the root rows and the related rows of an expand plan, [`Database::query_keys`] and [`Database::query_keys_delta`] for the rows whose key field is one of a set of values, and [`Database::expand_rows`] for the related rows of given rows) and writes with [`Database::write`]. Each write
//! batch that commits goes to [`Options::on_commit`] as a [`Commit`].
mod after_rows;
pub mod aggregate;
pub mod audit;
pub mod audit_read;
mod authority;
pub mod authorizer;
mod build_identity;
mod build_runs;
mod call_seq;
mod capture;
mod checkpoint;
pub mod connection;
mod cron;
pub mod database;
pub mod departures;
mod drain;
pub mod expand;
pub mod expr;
pub mod files;
pub mod grants;
pub mod guard;
pub mod hook_input;
mod job_tx;
mod jobs;
pub mod keys;
mod kv;
pub mod names;
pub mod offboard;
pub mod operator_runs;
pub mod operator_upgrades;
pub mod order;
pub mod package_lock;
pub mod package_ops;
pub mod package_scope;
pub mod packages;
mod progress;
mod raw_sql;
mod read_fragment;
pub mod read_only;
pub mod read_scan;
pub mod restore_marker;
mod route_codes;
pub mod rule;
mod rule_sql;
pub mod scalar;
pub mod schema;
pub mod search;
mod seat;
pub mod seed;
pub mod seeded;
mod server_read;
mod session;
mod shifted_clock;
mod stamp;
pub mod text_keys;
mod trace;
mod tx;
pub mod uninstall;
mod user_read;
mod users_fields;
mod wire;
mod write_guard;
mod write_key;
pub mod yjs;

pub use after_rows::{AfterSet, HookRef};
pub use aggregate::{
    AggregateError, AggregateFn, AggregateQuery, AggregateSnapshot, Group, MAX_AGGREGATE_BYTES, MAX_GROUP_FIELDS, MAX_GROUPS,
    MAX_MEASURE_NAME_BYTES, MAX_MEASURES, Measure, group_bytes,
};
pub use audit::{
    AUDIT_EVENT, AUDIT_REGISTRATION, ActorKind, AuditActor, AuditEntry, AuditEvent, AuditReaders, AuditRegistration,
    AuditRegistrationError, AuditSet,
};
pub use audit_read::{AuditCursor, AuditLogError, AuditOp, AuditPage, AuditQuery, AuditReader, AuditReaderCheck, AuditRow};
pub use authority::{Authority, CheckOperation};
pub use build_identity::{AppBuild, BuildIdentity, PackageBuild, ServerBuild};
pub use call_seq::CallSeq;
#[cfg(any(test, feature = "test-support"))]
pub use checkpoint::{CheckpointEvent, CheckpointMode, OnCheckpoint};
pub use connection::MAX_STORED_VALUE_BYTES;
pub use cron::CronRow;
pub use database::{
    AuditInstall, BackupOwnerError, Change, Clock, Commit, CommitMark, DEFAULT_FAILED_JOB_RETENTION, DEFAULT_MAX_CHANGE_BYTES,
    DEFAULT_TOMBSTONE_RETENTION, DEFAULT_WAL_CEILING, DEFAULT_WRITE_KEY_RETENTION, Database, DatabaseIdError, Delta, Durability,
    ExpandBound, FOLLOW_LIMIT, FollowError, FollowRead, HookTimer, MAX_DELTA_ENTRIES, MAX_SNAPSHOT_ROWS, NextGeneration,
    OPTIMIZE_GROWTH_ROWS, OPTIMIZE_INTERVAL, OldRow, Op, OpenError, OperationError, OptimizeReport, Options, Page, PageAfter, QueryError,
    ReadBound, ReadOptionError, ReadShape, Readers, RequestFault, Resume, ResumeRefusal, RowLimits, RowLimitsInvalid, Snapshot,
    SystemClock, SystemTimer, TRIM_INTERVAL, TrimReport, UserChange, WriteAlso, WriteClaim, WriteError, WriterEnd, WriterError,
    WriterPanicked, WriterWatch, backup_owner_id_of, database_file, ensure_backup_owner_id, page_after_range, raise_unstamped,
    replace_backup_owner_id, replace_database_id, replace_database_id_in, timer_is_held,
};
#[cfg(any(test, feature = "test-support"))]
pub use database::{FrozenTimer, TestClock};
pub use drain::{DEFAULT_DRAIN_CHUNK_ROWS, DRAIN_STEP_TRIES, DrainStep};
pub use expand::{
    ExpandError, ExpandLimits, ExpandNode, ExpandPlan, ExpandedSnapshot, Link, MAX_BACK_RELATION_ROWS, MAX_EXPAND_DEPTH,
    MAX_EXPAND_PATH_BYTES, MAX_EXPAND_PATHS, MAX_EXPANDED_BYTES, NodeRows,
};
pub use expr::{Expr, ExprError, SessionField};
pub use grants::{Capability, Grants, PackageGrants, is_listener_name};
pub use guard::{AUTH_SCOPE_FUNCTION, AuthGuard, Denied, explain as explain_denied};
pub use jobs::{ClaimedJob, JobEnd, JobKind, MAX_JOB_ERROR, MAX_JOB_PAYLOAD, NewJob, QueuedJob};
pub use keys::{KeyError, KeyField};
pub use kv::{KvAnswer, KvOp, MAX_KV_KEY_BYTES, MAX_KV_LIMIT_MAX, MAX_KV_LIST, MAX_KV_LIST_BYTES, MAX_KV_TTL_MS, MAX_KV_VALUE_BYTES};
#[cfg(any(test, feature = "test-support"))]
pub use names::test_id;
pub use names::{
    APP_PACKAGE, BUILTIN_PACKAGE, CollectionName, MAX_PACKAGE_NAME_BYTES, NameError, PackageName, RESERVED_PACKAGE_NAMES, RowId, UlidMaker,
    UserId, after_run_ulid, first_table_word, is_ulid, job_ulid, new_ulid, table_owner, ulid_bits, ulid_of_bits,
};
pub use offboard::{
    MAX_COUNT, MAX_COUNT_KEYS, OffboardCounts, OffboardError, OffboardInput, OffboardParties, OffboardPhase, OffboardPlan, OffboardReport,
    OffboardSource, OffboardTarget, OffboardTx, OffboardUser, RustStep, StepWork,
};
pub use order::{
    Direction, Extent, MAX_LIMIT, MAX_ORDER_TERMS, Nulls, OrderError, OrderTerm, OrderedSnapshot, Window, WindowEnd, compare_rows,
    effective_filter, server_code_order, window_range,
};
pub use package_lock::{GitIdentity, LockRow};
pub use packages::{PackageAccess, PackageRow};
pub use raw_sql::{
    ALLOWED_SQL_FUNCTIONS, DENIED_SQL_FUNCTIONS, MAX_SQL_RESULT_BYTES, MAX_SQL_TEXT_BYTES, SqlRow, SqlScope, SqlValue, TOTAL_SQL_FUNCTIONS,
    TriggerMap, run_unstamped,
};
pub use read_only::{READ_ONLY_MESSAGE, READ_ONLY_RETRY_AFTER_SECONDS, ReadOnly};
pub use route_codes::{MAX_CODE_TRIES, Redeemed, mac_eq};
pub use rule::{Exists, MAX_EXISTS, MAX_PAIRS, Operand, ROW_ALIAS, RowRule, RuleTree, Through, ThroughOperand, UserValue};
#[cfg(any(test, feature = "test-support"))]
pub use scalar::test_user;
pub use scalar::{
    MAX_DATE, MAX_INT, MAX_JSON_DEPTH, NotAScalar, Row, Scalar, SessionKindValue, SessionValues, StoredJson, StoredValueError, User, Value,
};
pub use schema::{
    Collection, DrainPath, Extractor, Field, FieldType, FileOptions, FilterSql, Index, OnDelete, Peers, Rules, Schema, SchemaError,
    YjsOptions, YjsText, index_name,
};
pub use search::{
    Analyzer, CheckedSearch, IndexNames, IndexObjects, MAX_SEARCH_FIELDS, MAX_SEARCH_OPS, MAX_SEARCH_TERMS, MAX_SEARCH_TEXT_BYTES,
    MAX_SNIPPET_TOKENS, MAX_SNIPPETS, MIN_PREFIX_CHARS, SEARCH_OPS_INTERVAL, Scope, SearchEngine, SearchError, SearchIndex, SearchQuery,
    SearchSpec, SearchSql, SnippetSpec, Term, engine, index_is_intact, indexed_tables, read_text, rebuild_index,
};
pub use seat::{SeatActor, SeatCause, SeatCodeSource, SeatCounts, SeatInput, SeatKind, SeatUser, is_seat_op};
#[cfg(any(test, feature = "test-support"))]
pub use seat::{SeatHook, SeatScript};
pub use server_read::{ByteStop, FindQuery, MAX_FIND_ROWS, RowsWithin};
pub use session::{
    Busy, DbError, HookAuthority, HookCall, HookDeadline, HookError, HookInput, HookKind, HookLimits, HookOutcome, HookReply, HookSession,
    HookTable, JobChecked, JobCommit, Limit, NewVersion, NoServerCode, OpKind, Operation, Origin, RecordChange, ServerCode, TimeoutKind,
    TxReply, TxRequest, TxServer, WriteSource, Written, call_backstop, hook_wall_default, transaction_wall_default, write_error,
};
pub use shifted_clock::ShiftedClock;
pub use trace::{Entered, TraceContext};
pub use tx::TxHandle;
pub use user_read::{
    MAX_READ_PIECES, MAX_READ_STATEMENT_BYTES, MAX_READ_TEXT_BYTES, MAX_READ_TIMEOUT, MAX_READ_VALUES, MAX_STREAM_BATCH,
    MAX_STREAM_BATCH_BYTES, Piece, ReadCancel, ReadOptions, Statement, UserRead,
};
pub use users_fields::{MergedUsers, merge_user_fields};
pub use wire::{Json, condition_from_str, read_condition, write_condition};
#[cfg(any(test, feature = "test-support"))]
pub use write_guard::GuardHold;
pub use write_guard::{Decided, GUARD_ATTEMPTS, GuardRead, GuardedOp, GuardedVersion, WriteGuard, WriteGuards, with_guard_retries};
pub use write_key::{Cut, JobWriteKey, WriteKey, WriteKeyError};
#[cfg(any(test, feature = "test-support"))]
pub use yjs::YjsAppendFault;
pub use yjs::{
    AppendBatch, AppendRefusal, Appended, BatchSource, Compacted, DocTarget, DocumentId, Loaded, ShareSource, StoreError, VersionKind,
    VersionRow, VersionWrite,
};
