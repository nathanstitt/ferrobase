//! The control store of the router (plan 9-2, rulings 4, 5, 6 and 44): one SQLite file, `<root>/control/router.sqlite`,
//! with the orgs, the package operations and the org events, and from plan 9-3 the custom host names, the mail domains,
//! the tables of the TLS service and the rollouts of a new binary.
//!
//! One writer thread owns the one connection that writes; it runs with `synchronous = FULL`, so a commit is on the disk
//! before the caller hears of it. Reads go through a second connection that is opened read-only. Each statement is
//! static text with bound values. The file has a schema version (`PRAGMA user_version`) from the first day: a version
//! that this router does not know stops the open, and the open changes nothing in such a file.
//!
//! A slug is checked ([`check_slug`]: the org name rule of the shard and the reserved list) before its row is written,
//! so each path that the router makes from a row has a checked name. A slug is never free again: an archived and a
//! purged org keep their row (ruling 5).
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::OpenOptions,
    io,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, mpsc},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, Row, params};

use crate::root::Root;

/// The event of the operation `?1` with the kind `?2` at `?3` (ruling 23): its org, and the detail
/// `{"id":…,"op":…,"state":…}` from its row.
const OPERATION_EVENT: &str = "INSERT INTO events (org, kind, at, detail) \
     SELECT org, ?2, ?3, json_object('id', id, 'op', kind, 'state', state) FROM operations WHERE id = ?1";

/// The path of the store file below the root (ruling 3).
pub const STORE_FILE: &str = "control/router.sqlite";

/// The schema version of the store that this router writes and reads (`PRAGMA user_version`).
/// Version 2 adds `unnamed_builds`; version 3 the tables of plan 9-3 (ruling 15). The router is not released, so a file
/// of an earlier version is a version that it does not know: no step moves an old file to the new version (9-3 ruling
/// 2).
pub const STORE_VERSION: u32 = 3;

/// The reserved slugs (ruling 6). Each slug that starts with [`ARCHIVED_PREFIX`] is reserved too.
pub const RESERVED_SLUGS: &[&str] =
    &["admin", "www", "services", "imap", "smtp", "api", "mail", "mx", "archived", "autoconfig", "autodiscover", "mta-sts"];

/// The start of each reserved slug of the archive (ruling 6).
pub const ARCHIVED_PREFIX: &str = "archived-";

/// The schema of version 3 (9-3 ruling 15). `unnamed_builds` holds each build that no org names, with the time at which
/// the router first saw it unnamed: the sweep keeps that time over a restart. `orgs.binary` is the binary of the org
/// (null: the default binary). `hostnames` and `mail_domains` are unique by name; an org has at most one primary host
/// name (the index `hostnames_primary`). `certs`, `acme_accounts` and `tls_names` are the store of the TLS service (9-3
/// ruling 6). At most one rollout is `active` or `halted` (the index `rollouts_open`, checklist 6).
const SCHEMA_V3: &str = "
CREATE TABLE orgs (
    id TEXT PRIMARY KEY NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL CHECK (status IN ('provisioning', 'active', 'suspended', 'archived', 'purging')),
    plan TEXT NOT NULL,
    app TEXT NOT NULL,
    hidden INTEGER NOT NULL CHECK (hidden IN (0, 1)),
    build_key TEXT,
    inputs_hash TEXT,
    created_at INTEGER NOT NULL,
    purged INTEGER NOT NULL CHECK (purged IN (0, 1)),
    binary TEXT
) STRICT;
CREATE TABLE operations (
    id INTEGER PRIMARY KEY,
    org TEXT NOT NULL REFERENCES orgs (id),
    kind TEXT NOT NULL,
    state TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    detail TEXT
) STRICT;
CREATE INDEX operations_open ON operations (ended_at);
CREATE TABLE hostnames (
    name TEXT PRIMARY KEY NOT NULL,
    org TEXT NOT NULL REFERENCES orgs (id),
    state TEXT NOT NULL CHECK (state IN ('pending', 'verified')),
    primary_name INTEGER NOT NULL CHECK (primary_name IN (0, 1)),
    added_at INTEGER NOT NULL,
    checked_at INTEGER,
    verified_at INTEGER,
    fails INTEGER NOT NULL CHECK (fails >= 0)
) STRICT;
CREATE INDEX hostnames_org ON hostnames (org);
CREATE UNIQUE INDEX hostnames_primary ON hostnames (org) WHERE primary_name = 1;
CREATE TABLE mail_domains (
    name TEXT PRIMARY KEY NOT NULL,
    org TEXT NOT NULL REFERENCES orgs (id),
    state TEXT NOT NULL CHECK (state IN ('pending', 'verified')),
    added_at INTEGER NOT NULL,
    checked_at INTEGER,
    verified_at INTEGER,
    fails INTEGER NOT NULL CHECK (fails >= 0)
) STRICT;
CREATE INDEX mail_domains_org ON mail_domains (org);
CREATE TABLE certs (
    name TEXT PRIMARY KEY NOT NULL,
    directory TEXT NOT NULL,
    chain_pem TEXT NOT NULL,
    key_der BLOB NOT NULL,
    not_after_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE acme_accounts (
    directory TEXT PRIMARY KEY NOT NULL,
    credentials TEXT NOT NULL
) STRICT;
CREATE TABLE tls_names (
    name TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL,
    added_at_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE rollouts (
    id INTEGER PRIMARY KEY,
    binary TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('active', 'halted', 'done')),
    parallel INTEGER NOT NULL CHECK (parallel > 0),
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    detail TEXT
) STRICT;
CREATE UNIQUE INDEX rollouts_open ON rollouts ((state <> 'done')) WHERE state <> 'done';
CREATE TABLE rollout_orgs (
    rollout INTEGER NOT NULL REFERENCES rollouts (id),
    org TEXT NOT NULL REFERENCES orgs (id),
    state TEXT NOT NULL CHECK (state IN ('pending', 'running', 'passed', 'reverted', 'failed')),
    from_binary TEXT,
    at INTEGER,
    detail TEXT,
    PRIMARY KEY (rollout, org)
) STRICT;
CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    org TEXT NOT NULL REFERENCES orgs (id),
    kind TEXT NOT NULL,
    at INTEGER NOT NULL,
    detail TEXT
) STRICT;
CREATE INDEX events_org ON events (org, id);
CREATE TABLE unnamed_builds (
    build_key TEXT PRIMARY KEY NOT NULL,
    since INTEGER NOT NULL
) STRICT;
PRAGMA user_version = 3;
";

/// The state of an operation that has started and has no end yet.
pub const OPERATION_STARTED: &str = "started";

/// The status of an org (ruling 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrgStatus {
    /// The create runs or stopped half way; a create with the same slug can run again (ruling 21).
    Provisioning,
    /// The org can open.
    Active,
    /// The org is closed and does not open.
    Suspended,
    /// The org is deleted: closed, its directory stays until a purge.
    Archived,
    /// The purge runs; a restart goes on with it.
    Purging,
}

impl OrgStatus {
    /// The text of the status in the store.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            OrgStatus::Provisioning => "provisioning",
            OrgStatus::Active => "active",
            OrgStatus::Suspended => "suspended",
            OrgStatus::Archived => "archived",
            OrgStatus::Purging => "purging",
        }
    }

    /// The status of the text `text`, or `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<OrgStatus> {
        match text {
            "provisioning" => Some(OrgStatus::Provisioning),
            "active" => Some(OrgStatus::Active),
            "suspended" => Some(OrgStatus::Suspended),
            "archived" => Some(OrgStatus::Archived),
            "purging" => Some(OrgStatus::Purging),
            _ => None,
        }
    }
}

impl fmt::Display for OrgStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One row of `orgs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgRow {
    /// The id of the org: a ULID that the store makes at the create. It never changes.
    pub id: String,
    /// The slug: the host label and the directory name of the org. It passed [`check_slug`].
    pub slug: String,
    /// The status.
    pub status: OrgStatus,
    /// The name of the plan (a section `[plans.<name>]` of `router.toml`).
    pub plan: String,
    /// The app: a key of `RouterSettings.app_dirs` (ruling 44).
    pub app: String,
    /// True for a hidden org (a drill org): the front gives it the 404 page.
    pub hidden: bool,
    /// The key of the current build, when there is one.
    pub build_key: Option<String>,
    /// The hash of the org files of the current build, when there is one.
    pub inputs_hash: Option<String>,
    /// The time of the create, in milliseconds since the Unix epoch.
    pub created_at: i64,
    /// True when the purge deleted the org directory.
    pub purged: bool,
    /// The SHA-256 in lower hex of the `ferrobase` binary of the org (a file `bin/ferrobase-<hex>`), or `None` for the
    /// default binary `router.ferrobaseBin` (9-3 ruling 30).
    pub binary: Option<String>,
    /// The primary custom host name of the org while that row is `verified` (9-3 ruling 13): the host of its public URL.
    /// A demoted primary row keeps its flag, but it is not given here until it is `verified` again.
    pub primary_host: Option<String>,
}

/// The static start of each `SELECT` of org rows: the columns of [`org_from_row`]. The last one is
/// [`OrgRow::primary_host`], the name of the verified primary row of the org.
macro_rules! org_columns {
    () => {
        "SELECT id, slug, status, plan, app, hidden, build_key, inputs_hash, created_at, purged, binary, \
         (SELECT name FROM hostnames WHERE hostnames.org = orgs.id AND primary_name = 1 AND state = 'verified') FROM orgs"
    };
}

/// The fields of a new org.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOrg {
    /// The slug; [`Store::create_org`] checks it with [`check_slug`].
    pub slug: String,
    /// The name of the plan.
    pub plan: String,
    /// The app: a key of `RouterSettings.app_dirs`.
    pub app: String,
    /// True for a hidden org.
    pub hidden: bool,
}

/// One change of an org row that [`Store::change_org`] writes together with its event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrgChange {
    /// A new status.
    Status(OrgStatus),
    /// A new value of the flag `hidden`.
    Hidden(bool),
    /// A new plan.
    Plan(String),
}

/// One row of `operations` (ruling 20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationRow {
    /// The id of the operation.
    pub id: i64,
    /// The id of the org.
    pub org: String,
    /// The kind (for example `install`).
    pub kind: String,
    /// The state: [`OPERATION_STARTED`] until the end.
    pub state: String,
    /// The start, in milliseconds since the Unix epoch.
    pub started_at: i64,
    /// The end, in milliseconds since the Unix epoch; `None` while it runs or when a restart cut it.
    pub ended_at: Option<i64>,
    /// A note of the end.
    pub detail: Option<String>,
}

/// The age of a `pending` row of `hostnames` or `mail_domains` at which an add of another org replaces it (9-3 rulings
/// 9 and 12): 7 days, in milliseconds.
pub const PENDING_REPLACE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The state of a row of `hostnames` or `mail_domains` (9-3 rulings 9 and 16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NameState {
    /// The DNS proof is not seen yet: the name does not route.
    Pending,
    /// The DNS proof was seen: the name routes to its org.
    Verified,
}

impl NameState {
    /// The text of the state in the store.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            NameState::Pending => "pending",
            NameState::Verified => "verified",
        }
    }

    /// The state of the text `text`, or `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<NameState> {
        match text {
            "pending" => Some(NameState::Pending),
            "verified" => Some(NameState::Verified),
            _ => None,
        }
    }
}

/// One row of `hostnames` or of `mail_domains` (9-3 rulings 9 and 16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRow {
    /// The name: a custom host name or a mail domain. The store does not check its form; the caller does.
    pub name: String,
    /// The id of the org that holds the name.
    pub org: String,
    /// The state.
    pub state: NameState,
    /// True for the one primary host name of the org (9-3 ruling 13); always false for a mail domain.
    pub primary: bool,
    /// The time of the add, in milliseconds since the Unix epoch.
    pub added_at: i64,
    /// The time of the last check of the DNS proof, when there was one.
    pub checked_at: Option<i64>,
    /// The time at which the row became `verified`; `None` while it is `pending`.
    pub verified_at: Option<i64>,
    /// The count of definitive "no" answers in a row (9-3 ruling 11).
    pub fails: u32,
}

/// The result of an add of a host name or a mail domain that the store accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameAdd {
    /// A new `pending` row.
    Added,
    /// The org holds the name already: the store changed nothing (9-3 ruling 34).
    Held,
    /// A `pending` row of another org of [`PENDING_REPLACE_MS`] or more was replaced by a new `pending` row (9-3 ruling
    /// 12).
    Replaced {
        /// The id of the org that held the name.
        from: String,
    },
}

/// What [`Store::record_hostname_check`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostCheck {
    /// The org no longer holds the row: nothing was written (checklist 4).
    Gone,
    /// The row is `verified`; `newly` when it was `pending` before.
    Verified {
        /// True for a move from `pending`.
        newly: bool,
    },
    /// The row stays `pending`.
    Pending,
    /// The row stays `verified` with `fails` definitive "no" answers in a row.
    Failing {
        /// The count after this check.
        fails: u32,
    },
    /// The row went back to `pending` (9-3 ruling 11).
    Demoted,
}

/// The insert of one event: the org `?1`, the kind `?2`, the time `?3` and the detail `?4`.
const INSERT_EVENT: &str = "INSERT INTO events (org, kind, at, detail) VALUES (?1, ?2, ?3, ?4)";

/// The result of a check of the DNS proof of a name, that [`Store::set_hostname_state`] and
/// [`Store::set_mail_domain_state`] write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameCheck {
    /// The new state.
    pub state: NameState,
    /// The time of the check, in milliseconds since the Unix epoch.
    pub at: i64,
    /// The count of definitive "no" answers in a row after the check.
    pub fails: u32,
}

/// The state of a rollout (9-3 ruling 30).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RolloutState {
    /// The task of the rollout takes the pending orgs. At most one rollout is active or halted.
    Active,
    /// The rollout stopped: by the operator, or at the first failed org. It can be active again.
    Halted,
    /// The rollout ended. It does not change again.
    Done,
}

impl RolloutState {
    /// The text of the state in the store.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RolloutState::Active => "active",
            RolloutState::Halted => "halted",
            RolloutState::Done => "done",
        }
    }

    /// The state of the text `text`, or `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<RolloutState> {
        match text {
            "active" => Some(RolloutState::Active),
            "halted" => Some(RolloutState::Halted),
            "done" => Some(RolloutState::Done),
            _ => None,
        }
    }
}

/// The state of one org in a rollout (9-3 ruling 30).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RolloutOrgState {
    /// The org waits for its turn.
    Pending,
    /// The move or the pre-open copy of the org runs.
    Running,
    /// The org uses the new binary.
    Passed,
    /// The org went back to its old binary.
    Reverted,
    /// The step of the org failed.
    Failed,
}

impl RolloutOrgState {
    /// The text of the state in the store.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RolloutOrgState::Pending => "pending",
            RolloutOrgState::Running => "running",
            RolloutOrgState::Passed => "passed",
            RolloutOrgState::Reverted => "reverted",
            RolloutOrgState::Failed => "failed",
        }
    }

    /// The state of the text `text`, or `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<RolloutOrgState> {
        match text {
            "pending" => Some(RolloutOrgState::Pending),
            "running" => Some(RolloutOrgState::Running),
            "passed" => Some(RolloutOrgState::Passed),
            "reverted" => Some(RolloutOrgState::Reverted),
            "failed" => Some(RolloutOrgState::Failed),
            _ => None,
        }
    }
}

/// One row of `rollouts` (9-3 ruling 30).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutRow {
    /// The id of the rollout.
    pub id: i64,
    /// The SHA-256 in lower hex of the new binary.
    pub binary: String,
    /// The state.
    pub state: RolloutState,
    /// The most orgs that the rollout moves at one time.
    pub parallel: u32,
    /// The start, in milliseconds since the Unix epoch.
    pub started_at: i64,
    /// The end (the state `done`), in milliseconds since the Unix epoch.
    pub ended_at: Option<i64>,
    /// A note of the last change of the state (for example the org that halted it); it never holds a secret.
    pub detail: Option<String>,
}

/// One row of `rollout_orgs` (9-3 ruling 30).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutOrgRow {
    /// The id of the rollout.
    pub rollout: i64,
    /// The id of the org.
    pub org: String,
    /// The state of the org in the rollout.
    pub state: RolloutOrgState,
    /// The binary of the org at the start of the rollout (`None` is the default binary): a revert goes back to it.
    pub from_binary: Option<String>,
    /// The time of the last change, in milliseconds since the Unix epoch.
    pub at: Option<i64>,
    /// A note of the last change; it never holds a secret.
    pub detail: Option<String>,
}

/// True when `text` is the name of a binary of `bin/`: a SHA-256 in lower hex (64 of `0-9` and `a-f`). The router makes
/// the path `bin/ferrobase-<text>` from it (9-3 ruling 29), so the store checks it before each write.
#[must_use]
pub fn is_binary_name(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// One row of `events` (ruling 23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    /// The id of the event; a later event has a larger id.
    pub id: i64,
    /// The id of the org.
    pub org: String,
    /// The kind (for example `open`, `close`, `crash`).
    pub kind: String,
    /// The time, in milliseconds since the Unix epoch.
    pub at: i64,
    /// A note; it never holds a secret.
    pub detail: Option<String>,
}

/// An error of the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The slug fails the org name rule of the shard (`is_org_name`).
    #[error("the slug is not a valid org name (1 to 63 of a-z, 0-9 and -, not first a hyphen)")]
    InvalidSlug,
    /// The slug is reserved (ruling 6).
    #[error("the slug is reserved")]
    SlugReserved,
    /// An org with the slug exists, in any status (a slug is never free again).
    #[error("an org with this slug exists")]
    SlugTaken,
    /// No org has this slug or id.
    #[error("no org has this name")]
    UnknownOrg,
    /// No operation with this id runs.
    #[error("no running operation has this id")]
    UnknownOperation,
    /// Another org holds the name: its row is `verified`, or `pending` and younger than [`PENDING_REPLACE_MS`].
    #[error("another org holds this name")]
    Taken,
    /// The org holds the most names of the table that the limit permits.
    #[error("the org holds {limit} names of this kind, the most that it can hold")]
    TooMany {
        /// The limit.
        limit: usize,
    },
    /// The org holds no row with this name.
    #[error("the org holds no such name")]
    UnknownName,
    /// The row of the name is not `verified` (only a verified custom host name can be the primary name).
    #[error("the name is not verified")]
    NotVerified,
    /// The name of a binary is not a SHA-256 in lower hex.
    #[error("the name of a binary is 64 of 0-9 and a-f (its SHA-256 in lower hex)")]
    InvalidBinary,
    /// The parallel count of a rollout is 0.
    #[error("a rollout moves at least one org at a time")]
    InvalidParallel,
    /// Another rollout is active or halted (one at a time, checklist 6).
    #[error("another rollout is active or halted")]
    RolloutActive,
    /// No rollout that has not ended has this id, or it has no row for this org.
    #[error("no rollout that has not ended has this id and org")]
    UnknownRollout,
    /// The file has a schema version that this router does not know.
    #[error("the control store has the schema version {found}; this router knows version {STORE_VERSION} only")]
    UnknownVersion {
        /// The version of the file.
        found: u32,
    },
    /// The file has version 0 and tables: it is not a store of the router.
    #[error("the control store file holds tables of another program")]
    Foreign,
    /// The path of the store is a link or not a regular file.
    #[error("the control store {0} is not a regular file")]
    NotAFile(PathBuf),
    /// A directory above the store file is a symbolic link.
    #[error(
        "the control store {path} is below the symbolic link {link}; the router refuses a symbolic link in the path of its store: give the path with no link"
    )]
    LinkAbove {
        /// The store file.
        path: PathBuf,
        /// The first directory above the file that is a link.
        link: PathBuf,
    },
    /// A row holds a value that the store does not write.
    #[error("a row of the control store holds the unknown value {0}")]
    BadRow(String),
    /// The file cannot be made or read.
    #[error("the control store file: {0}")]
    Io(#[from] io::Error),
    /// SQLite failed.
    #[error("the control store: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The writer thread or a read task ended.
    #[error("the control store is closed")]
    Closed,
    /// The system gives no random bytes for an org id.
    #[error("the system gives no random bytes")]
    Random,
}

impl StoreError {
    /// The fixed code of the error, for the admin answer.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            StoreError::InvalidSlug => "invalid_slug",
            StoreError::SlugReserved => "slug_reserved",
            StoreError::SlugTaken => "slug_taken",
            StoreError::UnknownOrg => "unknown_org",
            StoreError::UnknownOperation => "unknown_operation",
            StoreError::Taken => "name_taken",
            StoreError::TooMany { .. } => "too_many_names",
            StoreError::UnknownName => "unknown_name",
            StoreError::NotVerified => "not_verified",
            StoreError::InvalidBinary => "invalid_binary",
            StoreError::InvalidParallel => "invalid_parallel",
            StoreError::RolloutActive => "rollout_active",
            StoreError::UnknownRollout => "unknown_rollout",
            StoreError::UnknownVersion { .. } => "unknown_version",
            StoreError::Foreign => "foreign_store",
            // A link above the file is the same refusal as a link at the file: no new code.
            StoreError::NotAFile(_) | StoreError::LinkAbove { .. } => "not_a_file",
            StoreError::BadRow(_) => "bad_row",
            StoreError::Io(_) | StoreError::Sqlite(_) | StoreError::Closed | StoreError::Random => "store_failed",
        }
    }
}

/// Checks `slug` for a new org: the org name rule of the shard (ruling 24), then the reserved list (ruling 6), then the
/// rule of a DNS label, as the slug is the first label of the host of the org.
///
/// # Errors
///
/// [`StoreError::InvalidSlug`] or [`StoreError::SlugReserved`].
pub fn check_slug(slug: &str) -> Result<(), StoreError> {
    if !ferrobase_shard_protocol::is_org_name(slug) {
        return Err(StoreError::InvalidSlug);
    }
    if RESERVED_SLUGS.contains(&slug) || slug.starts_with(ARCHIVED_PREFIX) {
        return Err(StoreError::SlugReserved);
    }
    if !ferrobase_shard_protocol::is_dns_name(slug) {
        return Err(StoreError::InvalidSlug);
    }
    Ok(())
}

/// One write: it runs on the writer thread with the writer connection.
type WriteJob = Box<dyn FnOnce(&mut Connection) + Send>;

/// B12: the drop of this value at the end of the writer thread writes one `error` line when a panic ends the thread.
/// The normal end (each sender is gone) writes nothing.
struct WriterEnd;

impl Drop for WriterEnd {
    fn drop(&mut self) {
        if std::thread::panicking() {
            tracing::error!("the writer thread of the store ended by a panic; each later write of the store fails");
        }
    }
}

/// The control store. A clone shares the one writer and the one reader.
#[derive(Clone)]
pub struct Store {
    /// The queue of the writer thread; the thread ends when each clone is dropped.
    writer: mpsc::Sender<WriteJob>,
    /// The read-only connection.
    reader: Arc<Mutex<Connection>>,
    /// The count of the next reads of the rows of an org's names that fail (a fault of the tests).
    #[cfg(feature = "test-support")]
    failing_name_reads: Arc<std::sync::atomic::AtomicUsize>,
    /// The counts of the reads of each whole list: the orgs, the host names, the mail domains (for the tests).
    #[cfg(feature = "test-support")]
    list_reads: Arc<[std::sync::atomic::AtomicUsize; 3]>,
}

impl fmt::Debug for Store {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    /// Opens or makes the store of `root` (`<root>/control/router.sqlite`).
    ///
    /// # Errors
    ///
    /// See [`Store::open_file`].
    pub fn open(root: &Root) -> Result<Store, StoreError> {
        Store::open_file(&root.path().join(STORE_FILE))
    }

    /// Opens or makes the store file `path`. A new file is 0600; a link at `path` or above it is refused. When the
    /// writer thread ends by a panic, it writes one `error` line (`WriterEnd`); each later write gives
    /// [`StoreError::Closed`].
    ///
    /// # Errors
    ///
    /// The path is a link, is below a link or is not a regular file, the file is not a database, it has a schema
    /// version that this router does not know or tables of another program, or the writer thread does not start.
    pub fn open_file(path: &Path) -> Result<Store, StoreError> {
        // SQLite (`SQLITE_OPEN_NOFOLLOW`) refuses a link in any part of the path with only `CANTOPEN`; this names the
        // link, and `make_file` makes no file through it.
        if let Some(link) = crate::root::link_above(path)? {
            return Err(StoreError::LinkAbove { path: path.to_owned(), link });
        }
        make_file(path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut writer = ferrobase_data::connection::open_with_flags(path, flags)?;
        writer.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        migrate(&mut writer)?;
        writer.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;")?;
        let read_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let reader = ferrobase_data::connection::open_with_flags(path, read_flags)?;
        reader.execute_batch("PRAGMA busy_timeout = 5000;")?;
        let (sender, receiver) = mpsc::channel::<WriteJob>();
        ferrobase_spawn::thread("router-store").spawn(move || {
            let _end = WriterEnd;
            while let Ok(job) = receiver.recv() {
                job(&mut writer);
            }
        })?;
        Ok(Store {
            writer: sender,
            reader: Arc::new(Mutex::new(reader)),
            #[cfg(feature = "test-support")]
            failing_name_reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(feature = "test-support")]
            list_reads: Arc::default(),
        })
    }

    /// Runs `work` on the writer thread and gives its result.
    async fn write<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (answer, result) = tokio::sync::oneshot::channel();
        let job: WriteJob = Box::new(move |conn| {
            // A caller that went away no longer waits for the result; the write is done all the same.
            let _ = answer.send(work(conn));
        });
        self.writer.send(job).map_err(|_| StoreError::Closed)?;
        result.await.map_err(|_| StoreError::Closed)?
    }

    /// Runs `work` with the read-only connection on a blocking thread and gives its result.
    async fn read<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let reader = Arc::clone(&self.reader);
        ferrobase_spawn::spawn_blocking(move || {
            // A panic of an earlier read leaves no half state in a read-only connection.
            let conn = reader.lock().unwrap_or_else(PoisonError::into_inner);
            work(&conn)
        })
        .await
        .map_err(|_| StoreError::Closed)?
    }

    /// Runs `work` on the writer thread, as [`Store::write`] does, and waits for its result on the thread of the caller
    /// (9-3 ruling 6). Only for a caller on a blocking thread: the TLS store, whose methods the TLS service calls in
    /// `spawn_blocking`. A thread of the async runtime never calls it.
    pub(crate) fn write_blocking<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (answer, result) = mpsc::channel();
        let job: WriteJob = Box::new(move |conn| {
            // A caller that went away no longer waits for the result; the write is done all the same.
            let _ = answer.send(work(conn));
        });
        self.writer.send(job).map_err(|_| StoreError::Closed)?;
        result.recv().map_err(|_| StoreError::Closed)?
    }

    /// Runs `work` with the read-only connection on the thread of the caller (9-3 ruling 6). Only for a caller on a
    /// blocking thread, as [`Store::write_blocking`].
    pub(crate) fn read_blocking<T, F>(&self, work: F) -> Result<T, StoreError>
    where
        F: FnOnce(&Connection) -> Result<T, StoreError>,
    {
        // A panic of an earlier read leaves no half state in a read-only connection.
        let conn = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        work(&conn)
    }

    /// Makes the org `new` with the status `provisioning` at `at` (milliseconds since the Unix epoch).
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidSlug`], [`StoreError::SlugReserved`], [`StoreError::SlugTaken`] (also for an archived or a
    /// purged org), or a failure of the store.
    pub async fn create_org(&self, new: NewOrg, at: i64) -> Result<OrgRow, StoreError> {
        check_slug(&new.slug)?;
        let mut random = [0_u8; 10];
        getrandom::fill(&mut random).map_err(|_| StoreError::Random)?;
        let row = OrgRow {
            id: ferrobase_data::names::new_ulid(u64::try_from(at).unwrap_or(0), random),
            slug: new.slug,
            status: OrgStatus::Provisioning,
            plan: new.plan,
            app: new.app,
            hidden: new.hidden,
            build_key: None,
            inputs_hash: None,
            created_at: at,
            purged: false,
            binary: None,
            primary_host: None,
        };
        let written = row.clone();
        self.write(move |conn| {
            let inserted = conn
                .prepare_cached(
                    "INSERT INTO orgs (id, slug, status, plan, app, hidden, build_key, inputs_hash, created_at, purged)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, ?7, 0)",
                )?
                .execute(params![
                    written.id,
                    written.slug,
                    written.status.as_str(),
                    written.plan,
                    written.app,
                    written.hidden,
                    written.created_at
                ]);
            match inserted {
                Ok(_) => Ok(()),
                Err(error) if is_unique_violation(&error) => Err(StoreError::SlugTaken),
                Err(error) => Err(StoreError::Sqlite(error)),
            }
        })
        .await?;
        Ok(row)
    }

    /// The org with the slug `slug`, or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn org_by_slug(&self, slug: &str) -> Result<Option<OrgRow>, StoreError> {
        let slug = slug.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare_cached(concat!(org_columns!(), " WHERE slug = ?1"))?;
            let row = statement.query_row(params![slug], |row| Ok(org_from_row(row))).optional()?;
            row.transpose()
        })
        .await
    }

    /// Each org, in the order of the slugs.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn orgs(&self) -> Result<Vec<OrgRow>, StoreError> {
        #[cfg(feature = "test-support")]
        self.count_list_read(0);
        self.read(|conn| {
            let mut statement = conn.prepare_cached(concat!(org_columns!(), " ORDER BY slug"))?;
            let rows = statement.query_map([], |row| Ok(org_from_row(row)))?;
            let mut orgs = Vec::new();
            for row in rows {
                orgs.push(row??);
            }
            Ok(orgs)
        })
        .await
    }

    /// Sets the status of the org `slug`. The store checks no move: the admin ops do (ruling 5).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_status(&self, slug: &str, status: OrgStatus) -> Result<(), StoreError> {
        let slug = slug.to_owned();
        self.write(move |conn| {
            one_org(conn.prepare_cached("UPDATE orgs SET status = ?2 WHERE slug = ?1")?.execute(params![slug, status.as_str()])?)
        })
        .await
    }

    /// Marks the org `slug` as purged at `at`: the status `archived` and `purged = 1`, with the event `purged`, in one
    /// transaction (ruling 5; B6, as [`Store::change_org`]).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_purged(&self, slug: &str, at: i64) -> Result<(), StoreError> {
        let slug = slug.to_owned();
        self.write(move |conn| {
            // A dropped transaction rolls back: an error of the event undoes the change.
            let tx = conn.transaction()?;
            let id: String = tx
                .query_row("SELECT id FROM orgs WHERE slug = ?1", params![slug], |row| row.get(0))
                .optional()?
                .ok_or(StoreError::UnknownOrg)?;
            tx.execute("UPDATE orgs SET status = 'archived', purged = 1 WHERE id = ?1", params![id])?;
            tx.execute("INSERT INTO events (org, kind, at, detail) VALUES (?1, 'purged', ?2, NULL)", params![id, at])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Sets the flag `hidden` of the org `slug`.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_hidden(&self, slug: &str, hidden: bool) -> Result<(), StoreError> {
        let slug = slug.to_owned();
        self.write(move |conn| one_org(conn.prepare_cached("UPDATE orgs SET hidden = ?2 WHERE slug = ?1")?.execute(params![slug, hidden])?))
            .await
    }

    /// Sets the plan of the org `slug`.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_plan(&self, slug: &str, plan: &str) -> Result<(), StoreError> {
        let (slug, plan) = (slug.to_owned(), plan.to_owned());
        self.write(move |conn| one_org(conn.prepare_cached("UPDATE orgs SET plan = ?2 WHERE slug = ?1")?.execute(params![slug, plan])?))
            .await
    }

    /// Sets the current build of the org `slug`: its key and the hash of the org files that it was built from.
    ///
    /// Each caller holds the sweep lock of [`crate::builds::Builds`] (checklist 5): a sweep then never sees a key that is
    /// sealed but not yet named, nor deletes a key between its check and this write.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_build(&self, slug: &str, build_key: &str, inputs_hash: &str) -> Result<(), StoreError> {
        let (slug, build_key, inputs_hash) = (slug.to_owned(), build_key.to_owned(), inputs_hash.to_owned());
        self.write(move |conn| {
            let changed = conn.prepare_cached("UPDATE orgs SET build_key = ?2, inputs_hash = ?3 WHERE slug = ?1")?.execute(params![
                slug,
                build_key,
                inputs_hash
            ])?;
            one_org(changed)
        })
        .await
    }

    /// Records that no org names the build `build_key` since `at`; an earlier record of the key stays.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn mark_unnamed(&self, build_key: &str, at: i64) -> Result<(), StoreError> {
        let build_key = build_key.to_owned();
        self.write(move |conn| {
            conn.prepare_cached("INSERT OR IGNORE INTO unnamed_builds (build_key, since) VALUES (?1, ?2)")?
                .execute(params![build_key, at])?;
            Ok(())
        })
        .await
    }

    /// Removes the record of the build `build_key` (an org names it again, or it was deleted).
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn clear_unnamed(&self, build_key: &str) -> Result<(), StoreError> {
        let build_key = build_key.to_owned();
        self.write(move |conn| {
            conn.prepare_cached("DELETE FROM unnamed_builds WHERE build_key = ?1")?.execute(params![build_key])?;
            Ok(())
        })
        .await
    }

    /// Each recorded unnamed build, with the time since which no org names it.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn unnamed_builds(&self) -> Result<BTreeMap<String, i64>, StoreError> {
        self.read(|conn| {
            let mut statement = conn.prepare_cached("SELECT build_key, since FROM unnamed_builds")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<Result<BTreeMap<_, _>, _>>()?)
        })
        .await
    }

    /// Sets the plan of the org `slug` to `plan` only when its plan is still `expected` (a compare and set), with the
    /// event `plan` at `at` with `detail`, in one transaction: both, or neither. True when it wrote them; false when the
    /// plan is not `expected` (a later change of the operator stays).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store (then nothing is written).
    pub async fn change_plan_if(&self, slug: &str, expected: &str, plan: &str, at: i64, detail: &str) -> Result<bool, StoreError> {
        let (slug, expected, plan, detail) = (slug.to_owned(), expected.to_owned(), plan.to_owned(), detail.to_owned());
        self.write(move |conn| {
            // A dropped transaction rolls back: an error of the event undoes the change.
            let tx = conn.transaction()?;
            let id: String = tx
                .query_row("SELECT id FROM orgs WHERE slug = ?1", params![slug], |row| row.get(0))
                .optional()?
                .ok_or(StoreError::UnknownOrg)?;
            let changed = tx.execute("UPDATE orgs SET plan = ?3 WHERE id = ?1 AND plan = ?2", params![id, expected, plan])?;
            if changed == 0 {
                return Ok(false);
            }
            tx.execute("INSERT INTO events (org, kind, at, detail) VALUES (?1, 'plan', ?2, ?3)", params![id, at, detail])?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// The highest id of the operations, or 0 when there is none. Ids grow (no operation row is deleted): a later
    /// operation has a higher id.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn highest_operation(&self) -> Result<i64, StoreError> {
        self.read(|conn| Ok(conn.query_row("SELECT COALESCE(MAX(id), 0) FROM operations", [], |row| row.get(0))?)).await
    }

    /// Writes `change` of the org `slug` and its event (`kind` at `at`, with `detail`) in one transaction: both, or
    /// neither. `detail` never holds a secret (checklist 51). The store checks no move of a status: the admin ops do.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store (then nothing is written).
    pub async fn change_org(&self, slug: &str, change: OrgChange, kind: &str, at: i64, detail: Option<&str>) -> Result<(), StoreError> {
        let (slug, kind, detail) = (slug.to_owned(), kind.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            // A dropped transaction rolls back: an error of the event undoes the change.
            let tx = conn.transaction()?;
            let id: String = tx
                .query_row("SELECT id FROM orgs WHERE slug = ?1", params![slug], |row| row.get(0))
                .optional()?
                .ok_or(StoreError::UnknownOrg)?;
            match &change {
                OrgChange::Status(status) => tx.execute("UPDATE orgs SET status = ?2 WHERE id = ?1", params![id, status.as_str()])?,
                OrgChange::Hidden(hidden) => tx.execute("UPDATE orgs SET hidden = ?2 WHERE id = ?1", params![id, hidden])?,
                OrgChange::Plan(plan) => tx.execute("UPDATE orgs SET plan = ?2 WHERE id = ?1", params![id, plan])?,
            };
            tx.execute("INSERT INTO events (org, kind, at, detail) VALUES (?1, ?2, ?3, ?4)", params![id, kind, at, detail])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Writes the row of a new operation of the org `org` (an org id) with the state [`OPERATION_STARTED`], before
    /// its first change (ruling 20), with its event `operation_started` (ruling 23), and gives its id.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn start_operation(&self, org: &str, kind: &str, at: i64) -> Result<i64, StoreError> {
        self.insert_operation(org, kind, at, None).await
    }

    /// The row of a new operation and its event `operation_started` (ruling 23) in one transaction: both, or neither.
    async fn insert_operation(&self, org: &str, kind: &str, at: i64, detail: Option<&str>) -> Result<i64, StoreError> {
        let (org, kind, detail) = (org.to_owned(), kind.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            // A dropped transaction rolls back: an error of the event undoes the row.
            let tx = conn.transaction()?;
            let inserted = tx
                .prepare_cached("INSERT INTO operations (org, kind, state, started_at, detail) VALUES (?1, ?2, ?3, ?4, ?5)")?
                .execute(params![org, kind, OPERATION_STARTED, at, detail]);
            let id = match inserted {
                Ok(_) => tx.last_insert_rowid(),
                Err(error) if is_foreign_key_violation(&error) => return Err(StoreError::UnknownOrg),
                Err(error) => return Err(StoreError::Sqlite(error)),
            };
            tx.prepare_cached(OPERATION_EVENT)?.execute(params![id, "operation_started", at])?;
            tx.commit()?;
            Ok(id)
        })
        .await
    }

    /// [`Store::start_operation`] with the note `detail` of its start (the old build of a package operation, which the
    /// restore of ruling 20 needs). `detail` never holds a secret.
    ///
    /// # Errors
    ///
    /// As [`Store::start_operation`].
    pub async fn start_operation_with(&self, org: &str, kind: &str, at: i64, detail: &str) -> Result<i64, StoreError> {
        self.insert_operation(org, kind, at, Some(detail)).await
    }

    /// Ends the running operation `id` with the state `state` at `at`, and writes its event `operation_ended` (ruling
    /// 23) in the same transaction.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOperation`] when no running operation has the id, or a failure of the store.
    pub async fn end_operation(&self, id: i64, state: &str, at: i64, detail: Option<&str>) -> Result<(), StoreError> {
        let (state, detail) = (state.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let changed = tx
                .prepare_cached("UPDATE operations SET state = ?2, ended_at = ?3, detail = ?4 WHERE id = ?1 AND ended_at IS NULL")?
                .execute(params![id, state, at, detail])?;
            if changed != 1 {
                return Err(StoreError::UnknownOperation);
            }
            tx.prepare_cached(OPERATION_EVENT)?.execute(params![id, "operation_ended", at])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Sets the state of the running operation `id` to `state`; it stays with no end (M1, I1).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOperation`] when no running operation has the id, or a failure of the store.
    pub async fn set_operation_state(&self, id: i64, state: &str) -> Result<(), StoreError> {
        let state = state.to_owned();
        self.write(move |conn| {
            let changed =
                conn.prepare_cached("UPDATE operations SET state = ?2 WHERE id = ?1 AND ended_at IS NULL")?.execute(params![id, state])?;
            if changed == 1 { Ok(()) } else { Err(StoreError::UnknownOperation) }
        })
        .await
    }

    /// Sets the state of the running operation `id` to `state` and its note to `detail`; it stays with no end (the steps
    /// of a move, plan 9-3 ruling 24). `detail` never holds a secret.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOperation`] when no running operation has the id, or a failure of the store.
    pub async fn set_operation_step(&self, id: i64, state: &str, detail: &str) -> Result<(), StoreError> {
        let (state, detail) = (state.to_owned(), detail.to_owned());
        self.write(move |conn| {
            let changed = conn
                .prepare_cached("UPDATE operations SET state = ?2, detail = ?3 WHERE id = ?1 AND ended_at IS NULL")?
                .execute(params![id, state, detail])?;
            if changed == 1 { Ok(()) } else { Err(StoreError::UnknownOperation) }
        })
        .await
    }

    /// The operation `id`, or `None` when no operation has the id.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn operation(&self, id: i64) -> Result<Option<OperationRow>, StoreError> {
        self.read(move |conn| {
            let row = conn
                .prepare_cached("SELECT id, org, kind, state, started_at, ended_at, detail FROM operations WHERE id = ?1")?
                .query_row(params![id], |row| {
                    Ok(OperationRow {
                        id: row.get(0)?,
                        org: row.get(1)?,
                        kind: row.get(2)?,
                        state: row.get(3)?,
                        started_at: row.get(4)?,
                        ended_at: row.get(5)?,
                        detail: row.get(6)?,
                    })
                })
                .optional()?;
            Ok(row)
        })
        .await
    }

    /// The ids of the operations of the kind `kind` whose files stay (9-3 ruling 24): each one with no end, and each one
    /// that ended in the state `state` after `since`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn kept_operations(&self, kind: &str, state: &str, since: i64) -> Result<BTreeSet<i64>, StoreError> {
        let (kind, state) = (kind.to_owned(), state.to_owned());
        self.read(move |conn| {
            let mut statement =
                conn.prepare_cached("SELECT id FROM operations WHERE kind = ?1 AND (ended_at IS NULL OR (state = ?2 AND ended_at > ?3))")?;
            let ids = statement.query_map(params![kind, state, since], |row| row.get(0))?;
            Ok(ids.collect::<Result<BTreeSet<i64>, _>>()?)
        })
        .await
    }

    /// The last event of the kind `kind` of the org `org` (an org id), or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn last_event(&self, org: &str, kind: &str) -> Result<Option<EventRow>, StoreError> {
        let (org, kind) = (org.to_owned(), kind.to_owned());
        self.read(move |conn| {
            let row = conn
                .prepare_cached("SELECT id, org, kind, at, detail FROM events WHERE org = ?1 AND kind = ?2 ORDER BY id DESC LIMIT 1")?
                .query_row(params![org, kind], |row| {
                    Ok(EventRow { id: row.get(0)?, org: row.get(1)?, kind: row.get(2)?, at: row.get(3)?, detail: row.get(4)? })
                })
                .optional()?;
            Ok(row)
        })
        .await
    }

    /// True when the org `org` (an org id) has an operation with no end: the org does not open until it ends (I1).
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn has_open_operation(&self, org: &str) -> Result<bool, StoreError> {
        let org = org.to_owned();
        self.read(move |conn| {
            let found =
                conn.prepare_cached("SELECT 1 FROM operations WHERE org = ?1 AND ended_at IS NULL LIMIT 1")?.exists(params![org])?;
            Ok(found)
        })
        .await
    }

    /// Each operation of the org `org` (an org id), in the order of their start.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn operations(&self, org: &str) -> Result<Vec<OperationRow>, StoreError> {
        let org = org.to_owned();
        self.read(move |conn| {
            let mut statement = conn
                .prepare_cached("SELECT id, org, kind, state, started_at, ended_at, detail FROM operations WHERE org = ?1 ORDER BY id")?;
            let rows = statement.query_map(params![org], |row| {
                Ok(OperationRow {
                    id: row.get(0)?,
                    org: row.get(1)?,
                    kind: row.get(2)?,
                    state: row.get(3)?,
                    started_at: row.get(4)?,
                    ended_at: row.get(5)?,
                    detail: row.get(6)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// The last operation of the kind `kind` of the org `org` (an org id), or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn last_operation(&self, org: &str, kind: &str) -> Result<Option<OperationRow>, StoreError> {
        let (org, kind) = (org.to_owned(), kind.to_owned());
        self.read(move |conn| {
            let row = conn
                .prepare_cached(
                    "SELECT id, org, kind, state, started_at, ended_at, detail FROM operations WHERE org = ?1 AND kind = ?2 ORDER BY id DESC LIMIT 1",
                )?
                .query_row(params![org, kind], |row| {
                    Ok(OperationRow {
                        id: row.get(0)?,
                        org: row.get(1)?,
                        kind: row.get(2)?,
                        state: row.get(3)?,
                        started_at: row.get(4)?,
                        ended_at: row.get(5)?,
                        detail: row.get(6)?,
                    })
                })
                .optional()?;
            Ok(row)
        })
        .await
    }

    /// Each operation with no end, in the order of their start: the router restores each at its start (ruling 20).
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn open_operations(&self) -> Result<Vec<OperationRow>, StoreError> {
        self.read(|conn| {
            let mut statement = conn.prepare_cached(
                "SELECT id, org, kind, state, started_at, ended_at, detail FROM operations WHERE ended_at IS NULL ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(OperationRow {
                    id: row.get(0)?,
                    org: row.get(1)?,
                    kind: row.get(2)?,
                    state: row.get(3)?,
                    started_at: row.get(4)?,
                    ended_at: row.get(5)?,
                    detail: row.get(6)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// Writes an event of the org `org` (an org id) and gives its id. `detail` never holds a secret (checklist 51).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn add_event(&self, org: &str, kind: &str, at: i64, detail: Option<&str>) -> Result<i64, StoreError> {
        let (org, kind, detail) = (org.to_owned(), kind.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            let inserted = conn
                .prepare_cached("INSERT INTO events (org, kind, at, detail) VALUES (?1, ?2, ?3, ?4)")?
                .execute(params![org, kind, at, detail]);
            match inserted {
                Ok(_) => Ok(conn.last_insert_rowid()),
                Err(error) if is_foreign_key_violation(&error) => Err(StoreError::UnknownOrg),
                Err(error) => Err(StoreError::Sqlite(error)),
            }
        })
        .await
    }

    /// The events of the org `org` (an org id), in the order of their writes.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn events(&self, org: &str) -> Result<Vec<EventRow>, StoreError> {
        let org = org.to_owned();
        self.read(move |conn| {
            let mut statement = conn.prepare_cached("SELECT id, org, kind, at, detail FROM events WHERE org = ?1 ORDER BY id")?;
            let rows = statement.query_map(params![org], |row| {
                Ok(EventRow { id: row.get(0)?, org: row.get(1)?, kind: row.get(2)?, at: row.get(3)?, detail: row.get(4)? })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// Each host name of the org `org` (an org id), in the order of the names.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn hostnames_of(&self, org: &str) -> Result<Vec<NameRow>, StoreError> {
        self.names_of(&HOSTNAMES, Some(org)).await
    }

    /// Each host name of each org, in the order of the names.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn hostnames(&self) -> Result<Vec<NameRow>, StoreError> {
        self.names_of(&HOSTNAMES, None).await
    }

    /// The row of the host name `name`, or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn hostname(&self, name: &str) -> Result<Option<NameRow>, StoreError> {
        self.name_row(&HOSTNAMES, name).await
    }

    /// Adds the host name `name` as `pending` for the org `org` (an org id) at `at`, when the org holds fewer than
    /// `limit` host names (9-3 ruling 9). The check of the holder, the replace of an old `pending` row of another org
    /// (9-3 ruling 12), the count and the write are one transaction. The store does not check the form of the name.
    ///
    /// # Errors
    ///
    /// [`StoreError::Taken`], [`StoreError::TooMany`], [`StoreError::UnknownOrg`], or a failure of the store (then
    /// nothing is written).
    pub async fn add_hostname(&self, org: &str, name: &str, at: i64, limit: usize) -> Result<NameAdd, StoreError> {
        self.add_name(&HOSTNAMES, org, name, at, limit).await
    }

    /// Writes the check `check` of the host name `name`, only when the org `org` (an org id) holds it: a row that
    /// another org holds now, or that was removed, is not written (checklist 4). `verified_at` keeps the time of the
    /// first verify while the row stays `verified`; a `pending` row has none.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownName`] when the org holds no such row, or a failure of the store.
    pub async fn set_hostname_state(&self, name: &str, org: &str, check: NameCheck) -> Result<(), StoreError> {
        self.set_name_state(&HOSTNAMES, name, org, check).await
    }

    /// Removes the host name `name`, only when the org `org` (an org id) holds it (9-3 ruling 14).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownName`] when the org holds no such row, or a failure of the store.
    pub async fn remove_hostname(&self, name: &str, org: &str) -> Result<(), StoreError> {
        self.remove_name(&HOSTNAMES, name, org).await
    }

    /// Makes `name` the one primary host name of the org `org` (an org id), and clears the primary flag of each other
    /// name of the org, in one transaction (9-3 ruling 13). `None` clears the flag only. Only a `verified` row can be
    /// the primary.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownName`] when the org holds no row `name`, [`StoreError::NotVerified`] when the row is not
    /// `verified` (then nothing changes), or a failure of the store.
    pub async fn set_primary(&self, org: &str, name: Option<&str>) -> Result<(), StoreError> {
        let (org, name) = (org.to_owned(), name.map(str::to_owned));
        self.write(move |conn| {
            // A dropped transaction rolls back: an error after the clear undoes it.
            let tx = conn.transaction()?;
            if let Some(name) = &name {
                let state: Option<String> = tx
                    .prepare_cached("SELECT state FROM hostnames WHERE name = ?1 AND org = ?2")?
                    .query_row(params![name, org], |row| row.get(0))
                    .optional()?;
                match state {
                    None => return Err(StoreError::UnknownName),
                    Some(state) if state != NameState::Verified.as_str() => return Err(StoreError::NotVerified),
                    Some(_) => {}
                }
            }
            tx.prepare_cached("UPDATE hostnames SET primary_name = 0 WHERE org = ?1 AND primary_name = 1")?.execute(params![org])?;
            if let Some(name) = &name {
                tx.prepare_cached("UPDATE hostnames SET primary_name = 1 WHERE name = ?1 AND org = ?2")?.execute(params![name, org])?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Writes one check of the DNS proof of the host name `name` of the org `org` (an org id) at `at`, in one
    /// transaction that reads the row again (9-3 rulings 10 and 11; checklist 4): a row that the org no longer holds (a
    /// remove or a move ran during the lookup) is not written. `proved` makes the row `verified` with no fails; a "no"
    /// keeps a `pending` row `pending`, and counts one more fail of a `verified` row, which goes back to `pending` at
    /// `demote_after` fails. A move to `verified` writes the event `hostname_verified`, a move back `hostname_lost`, in
    /// the same transaction. Call it only for a definitive answer.
    ///
    /// # Errors
    ///
    /// A failure of the store (then nothing is written).
    pub async fn record_hostname_check(
        &self,
        name: &str,
        org: &str,
        proved: bool,
        at: i64,
        demote_after: u32,
    ) -> Result<HostCheck, StoreError> {
        self.record_check(&HOSTNAMES, name, org, proved, at, demote_after).await
    }

    /// [`Store::record_hostname_check`] in the name table `table`, with its events.
    async fn record_check(
        &self,
        table: &'static NameSql,
        name: &str,
        org: &str,
        proved: bool,
        at: i64,
        demote_after: u32,
    ) -> Result<HostCheck, StoreError> {
        let (name, org) = (name.to_owned(), org.to_owned());
        self.write(move |conn| {
            // A dropped transaction rolls back: an error after the update undoes it.
            let tx = conn.transaction()?;
            let row: Option<(String, u32)> =
                tx.prepare_cached(table.state_of)?.query_row(params![name, org], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
            let Some((state, fails)) = row else { return Ok(HostCheck::Gone) };
            let state = NameState::parse(&state).ok_or(StoreError::BadRow(state))?;
            let (outcome, new_state, new_fails) = match (proved, state) {
                (true, NameState::Pending) => (HostCheck::Verified { newly: true }, NameState::Verified, 0),
                (true, NameState::Verified) => (HostCheck::Verified { newly: false }, NameState::Verified, 0),
                (false, NameState::Pending) => (HostCheck::Pending, NameState::Pending, 0),
                (false, NameState::Verified) if fails.saturating_add(1) >= demote_after => (HostCheck::Demoted, NameState::Pending, 0),
                (false, NameState::Verified) => {
                    let fails = fails.saturating_add(1);
                    (HostCheck::Failing { fails }, NameState::Verified, fails)
                }
            };
            tx.prepare_cached(table.set_state)?.execute(params![name, org, new_state.as_str(), at, new_fails])?;
            let event = match outcome {
                HostCheck::Verified { newly: true } => Some(table.verified_event),
                HostCheck::Demoted => Some(table.lost_event),
                _ => None,
            };
            if let Some(kind) = event {
                let detail = serde_json::json!({ "name": name }).to_string();
                tx.prepare_cached(INSERT_EVENT)?.execute(params![org, kind, at, detail])?;
            }
            tx.commit()?;
            Ok(outcome)
        })
        .await
    }

    /// Moves the host name `name` from the org `from` to the org `to` (org ids) as a `verified` row of `to` (9-3 ruling
    /// 12), in one transaction: only when `from` still holds the row and `to` holds fewer than `limit` host names. The
    /// row of `from` is deleted (with its primary flag), and each org gets an event: `hostname_moved` for `from`,
    /// `hostname_verified` for `to`. The caller checked the DNS proof of `to`.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownName`] when `from` no longer holds the row (then nothing changes), [`StoreError::TooMany`],
    /// [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn move_hostname(&self, name: &str, from: &str, to: &str, at: i64, limit: usize) -> Result<(), StoreError> {
        self.move_name(&HOSTNAMES, name, from, to, at, limit).await
    }

    /// [`Store::move_hostname`] in the name table `table`, with its events.
    async fn move_name(&self, table: &'static NameSql, name: &str, from: &str, to: &str, at: i64, limit: usize) -> Result<(), StoreError> {
        let (name, from, to) = (name.to_owned(), from.to_owned(), to.to_owned());
        self.write(move |conn| {
            // A dropped transaction rolls back: a refusal after the delete keeps the row of `from`.
            let tx = conn.transaction()?;
            let holder: Option<String> = tx.prepare_cached(table.holder_of)?.query_row(params![name], |row| row.get(0)).optional()?;
            if holder.as_deref() != Some(from.as_str()) {
                return Err(StoreError::UnknownName);
            }
            tx.prepare_cached(table.delete_name)?.execute(params![name])?;
            let held: i64 = tx.prepare_cached(table.count)?.query_row(params![to], |row| row.get(0))?;
            if usize::try_from(held).unwrap_or(usize::MAX) >= limit {
                return Err(StoreError::TooMany { limit });
            }
            match tx.prepare_cached(table.insert_verified)?.execute(params![name, to, at]) {
                Ok(_) => {}
                Err(error) if is_foreign_key_violation(&error) => return Err(StoreError::UnknownOrg),
                Err(error) => return Err(StoreError::Sqlite(error)),
            }
            let to_from = serde_json::json!({ "name": name, "to": to }).to_string();
            tx.prepare_cached(INSERT_EVENT)?.execute(params![from, table.moved_event, at, to_from])?;
            let from_to = serde_json::json!({ "name": name, "from": from }).to_string();
            tx.prepare_cached(INSERT_EVENT)?.execute(params![to, table.verified_event, at, from_to])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Removes each host name of the org `org` (an org id) and gives their names (the purge of the org frees its names).
    ///
    /// # Errors
    ///
    /// A failure of the store (then nothing is removed).
    pub async fn remove_hostnames_of(&self, org: &str) -> Result<Vec<String>, StoreError> {
        self.remove_names_of(&HOSTNAMES, org).await
    }

    /// [`Store::move_hostname`] for a mail domain, with the events `mail_domain_moved` and `mail_domain_verified`.
    ///
    /// # Errors
    ///
    /// As [`Store::move_hostname`].
    pub async fn move_mail_domain(&self, name: &str, from: &str, to: &str, at: i64, limit: usize) -> Result<(), StoreError> {
        self.move_name(&MAIL_DOMAINS, name, from, to, at, limit).await
    }

    /// [`Store::remove_hostnames_of`] for the mail domains of the org `org`.
    ///
    /// # Errors
    ///
    /// A failure of the store (then nothing is removed).
    pub async fn remove_mail_domains_of(&self, org: &str) -> Result<Vec<String>, StoreError> {
        self.remove_names_of(&MAIL_DOMAINS, org).await
    }

    /// Removes each row of the org `org` of the name table `table` in one transaction, and gives their names.
    async fn remove_names_of(&self, table: &'static NameSql, org: &str) -> Result<Vec<String>, StoreError> {
        let org = org.to_owned();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let mut names = Vec::new();
            {
                let mut statement = tx.prepare_cached(table.names_of_org)?;
                for name in statement.query_map(params![org], |row| row.get::<_, String>(0))? {
                    names.push(name?);
                }
            }
            tx.prepare_cached(table.delete_of_org)?.execute(params![org])?;
            tx.commit()?;
            Ok(names)
        })
        .await
    }

    /// Each mail domain of the org `org` (an org id), in the order of the names.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn mail_domains_of(&self, org: &str) -> Result<Vec<NameRow>, StoreError> {
        self.names_of(&MAIL_DOMAINS, Some(org)).await
    }

    /// Each mail domain of each org, in the order of the names.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn mail_domains(&self) -> Result<Vec<NameRow>, StoreError> {
        self.names_of(&MAIL_DOMAINS, None).await
    }

    /// The row of the mail domain `name`, or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn mail_domain(&self, name: &str) -> Result<Option<NameRow>, StoreError> {
        self.name_row(&MAIL_DOMAINS, name).await
    }

    /// [`Store::add_hostname`] for a mail domain (9-3 ruling 16).
    ///
    /// # Errors
    ///
    /// As [`Store::add_hostname`].
    pub async fn add_mail_domain(&self, org: &str, name: &str, at: i64, limit: usize) -> Result<NameAdd, StoreError> {
        self.add_name(&MAIL_DOMAINS, org, name, at, limit).await
    }

    /// [`Store::set_hostname_state`] for a mail domain.
    ///
    /// # Errors
    ///
    /// As [`Store::set_hostname_state`].
    pub async fn set_mail_domain_state(&self, name: &str, org: &str, check: NameCheck) -> Result<(), StoreError> {
        self.set_name_state(&MAIL_DOMAINS, name, org, check).await
    }

    /// [`Store::remove_hostname`] for a mail domain.
    ///
    /// # Errors
    ///
    /// As [`Store::remove_hostname`].
    pub async fn remove_mail_domain(&self, name: &str, org: &str) -> Result<(), StoreError> {
        self.remove_name(&MAIL_DOMAINS, name, org).await
    }

    /// [`Store::record_hostname_check`] for a mail domain.
    ///
    /// # Errors
    ///
    /// As [`Store::record_hostname_check`].
    pub async fn record_mail_domain_check(
        &self,
        name: &str,
        org: &str,
        proved: bool,
        at: i64,
        demote_after: u32,
    ) -> Result<HostCheck, StoreError> {
        self.record_check(&MAIL_DOMAINS, name, org, proved, at, demote_after).await
    }

    /// The rows of the name table `table`: of the org `org` (an org id), or of each org.
    async fn names_of(&self, table: &'static NameSql, org: Option<&str>) -> Result<Vec<NameRow>, StoreError> {
        #[cfg(feature = "test-support")]
        if org.is_some() && table.verified_event == MAIL_DOMAINS.verified_event && self.take_failing_name_read() {
            return Err(StoreError::Closed);
        }
        #[cfg(feature = "test-support")]
        if org.is_none() {
            self.count_list_read(if table.verified_event == HOSTNAMES.verified_event { 1 } else { 2 });
        }
        let org = org.map(str::to_owned);
        self.read(move |conn| {
            let mut rows = Vec::new();
            match &org {
                Some(org) => {
                    let mut statement = conn.prepare_cached(table.of_org)?;
                    for row in statement.query_map(params![org], |row| Ok(name_from_row(row)))? {
                        rows.push(row??);
                    }
                }
                None => {
                    let mut statement = conn.prepare_cached(table.all)?;
                    for row in statement.query_map([], |row| Ok(name_from_row(row)))? {
                        rows.push(row??);
                    }
                }
            }
            Ok(rows)
        })
        .await
    }

    /// The row `name` of the name table `table`, or `None`.
    async fn name_row(&self, table: &'static NameSql, name: &str) -> Result<Option<NameRow>, StoreError> {
        let name = name.to_owned();
        self.read(move |conn| {
            let row = conn.prepare_cached(table.one)?.query_row(params![name], |row| Ok(name_from_row(row))).optional()?;
            row.transpose()
        })
        .await
    }

    /// The add of [`Store::add_hostname`] in the name table `table`.
    async fn add_name(&self, table: &'static NameSql, org: &str, name: &str, at: i64, limit: usize) -> Result<NameAdd, StoreError> {
        let (org, name) = (org.to_owned(), name.to_owned());
        self.write(move |conn| {
            // A dropped transaction rolls back: a refusal after the delete of a replaced row keeps that row.
            let tx = conn.transaction()?;
            let holder: Option<(String, String, i64)> =
                tx.prepare_cached(table.holder)?.query_row(params![name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?;
            let mut outcome = NameAdd::Added;
            if let Some((holder, state, added_at)) = holder {
                if holder == org {
                    return Ok(NameAdd::Held);
                }
                // Only a `pending` row of 7 days or more gives way (9-3 ruling 12); a `verified` row moves only by a
                // verify of the other org (checklist 11).
                let replaceable = state == NameState::Pending.as_str() && at.saturating_sub(added_at) >= PENDING_REPLACE_MS;
                if !replaceable {
                    return Err(StoreError::Taken);
                }
                tx.prepare_cached(table.delete_name)?.execute(params![name])?;
                outcome = NameAdd::Replaced { from: holder };
            }
            let held: i64 = tx.prepare_cached(table.count)?.query_row(params![org], |row| row.get(0))?;
            if usize::try_from(held).unwrap_or(usize::MAX) >= limit {
                return Err(StoreError::TooMany { limit });
            }
            match tx.prepare_cached(table.insert)?.execute(params![name, org, at]) {
                Ok(_) => {}
                Err(error) if is_foreign_key_violation(&error) => return Err(StoreError::UnknownOrg),
                Err(error) => return Err(StoreError::Sqlite(error)),
            }
            tx.commit()?;
            Ok(outcome)
        })
        .await
    }

    /// The write of [`Store::set_hostname_state`] in the name table `table`.
    async fn set_name_state(&self, table: &'static NameSql, name: &str, org: &str, check: NameCheck) -> Result<(), StoreError> {
        let (name, org) = (name.to_owned(), org.to_owned());
        self.write(move |conn| {
            // One statement: the condition on the org and the write are atomic (checklist 4).
            let changed = conn.prepare_cached(table.set_state)?.execute(params![name, org, check.state.as_str(), check.at, check.fails])?;
            if changed == 1 { Ok(()) } else { Err(StoreError::UnknownName) }
        })
        .await
    }

    /// The remove of [`Store::remove_hostname`] in the name table `table`.
    async fn remove_name(&self, table: &'static NameSql, name: &str, org: &str) -> Result<(), StoreError> {
        let (name, org) = (name.to_owned(), org.to_owned());
        self.write(move |conn| {
            let changed = conn.prepare_cached(table.remove)?.execute(params![name, org])?;
            if changed == 1 { Ok(()) } else { Err(StoreError::UnknownName) }
        })
        .await
    }

    /// Sets the binary of the org `slug` (9-3 ruling 30): the SHA-256 in lower hex of a binary of `bin/`, or `None` for
    /// the default binary.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidBinary`] (then nothing is written), [`StoreError::UnknownOrg`], or a failure of the store.
    pub async fn set_binary(&self, slug: &str, binary: Option<&str>) -> Result<(), StoreError> {
        if binary.is_some_and(|name| !is_binary_name(name)) {
            return Err(StoreError::InvalidBinary);
        }
        let (slug, binary) = (slug.to_owned(), binary.map(str::to_owned));
        self.write(move |conn| one_org(conn.prepare_cached("UPDATE orgs SET binary = ?2 WHERE slug = ?1")?.execute(params![slug, binary])?))
            .await
    }

    /// Starts a rollout of the binary `binary` at `at` that moves at most `parallel` orgs at one time (9-3 ruling 30):
    /// the `active` row and one `pending` row for each org of `orgs` (org ids), with the binary that the org has now, in
    /// one transaction. At most one rollout is active or halted (checklist 6). Gives the id of the rollout.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidBinary`], [`StoreError::InvalidParallel`], [`StoreError::RolloutActive`],
    /// [`StoreError::UnknownOrg`], or a failure of the store (then nothing is written).
    pub async fn start_rollout(&self, binary: &str, parallel: u32, orgs: &[String], at: i64) -> Result<i64, StoreError> {
        if !is_binary_name(binary) {
            return Err(StoreError::InvalidBinary);
        }
        if parallel == 0 {
            return Err(StoreError::InvalidParallel);
        }
        let binary = binary.to_owned();
        let orgs: std::collections::BTreeSet<String> = orgs.iter().cloned().collect();
        self.write(move |conn| {
            // A dropped transaction rolls back: an unknown org undoes the rollout row and each org row.
            let tx = conn.transaction()?;
            let inserted = tx
                .prepare_cached("INSERT INTO rollouts (binary, state, parallel, started_at, ended_at, detail) VALUES (?1, 'active', ?2, ?3, NULL, NULL)")?
                .execute(params![binary, parallel, at]);
            match inserted {
                Ok(_) => {}
                Err(error) if is_unique_violation(&error) => return Err(StoreError::RolloutActive),
                Err(error) => return Err(StoreError::Sqlite(error)),
            }
            let id = tx.last_insert_rowid();
            for org in &orgs {
                let added = tx
                    .prepare_cached(
                        "INSERT INTO rollout_orgs (rollout, org, state, from_binary, at, detail)
                         SELECT ?1, id, 'pending', binary, ?3, NULL FROM orgs WHERE id = ?2",
                    )?
                    .execute(params![id, org, at])?;
                if added != 1 {
                    return Err(StoreError::UnknownOrg);
                }
            }
            tx.commit()?;
            Ok(id)
        })
        .await
    }

    /// The rollout `id`, or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn rollout(&self, id: i64) -> Result<Option<RolloutRow>, StoreError> {
        self.read(move |conn| {
            let row = conn
                .prepare_cached("SELECT id, binary, state, parallel, started_at, ended_at, detail FROM rollouts WHERE id = ?1")?
                .query_row(params![id], |row| Ok(rollout_from_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Each rollout, in the order of their start.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn rollouts(&self) -> Result<Vec<RolloutRow>, StoreError> {
        self.read(|conn| {
            let mut statement =
                conn.prepare_cached("SELECT id, binary, state, parallel, started_at, ended_at, detail FROM rollouts ORDER BY id")?;
            let mut rows = Vec::new();
            for row in statement.query_map([], |row| Ok(rollout_from_row(row)))? {
                rows.push(row??);
            }
            Ok(rows)
        })
        .await
    }

    /// The org rows of the rollout `id`, in the order of the org ids.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn rollout_orgs(&self, id: i64) -> Result<Vec<RolloutOrgRow>, StoreError> {
        self.read(move |conn| {
            let mut statement = conn
                .prepare_cached("SELECT rollout, org, state, from_binary, at, detail FROM rollout_orgs WHERE rollout = ?1 ORDER BY org")?;
            let mut rows = Vec::new();
            for row in statement.query_map(params![id], |row| Ok(rollout_org_from_row(row)))? {
                rows.push(row??);
            }
            Ok(rows)
        })
        .await
    }

    /// Sets the state of the rollout `id` that has not ended to `state` at `at`, with the note `detail` (it never holds
    /// a secret). `done` writes the end; a `done` rollout does not change again.
    ///
    /// # Errors
    ///
    /// [`StoreError::RolloutActive`] for `active` while another rollout is active, [`StoreError::UnknownRollout`], or a
    /// failure of the store.
    pub async fn set_rollout_state(&self, id: i64, state: RolloutState, at: i64, detail: Option<&str>) -> Result<(), StoreError> {
        let detail = detail.map(str::to_owned);
        self.write(move |conn| {
            let changed = conn
                .prepare_cached(
                    "UPDATE rollouts SET state = ?2, ended_at = CASE WHEN ?2 = 'done' THEN ?3 ELSE NULL END, detail = ?4
                     WHERE id = ?1 AND state <> 'done'",
                )?
                .execute(params![id, state.as_str(), at, detail]);
            match changed {
                Ok(1) => Ok(()),
                Ok(_) => Err(StoreError::UnknownRollout),
                Err(error) if is_unique_violation(&error) => Err(StoreError::RolloutActive),
                Err(error) => Err(StoreError::Sqlite(error)),
            }
        })
        .await
    }

    /// Sets the state of the org `org` (an org id) in the rollout `id` to `state` at `at`, with the note `detail` (it
    /// never holds a secret).
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownRollout`] when the rollout has no row for the org or is `done`, or a failure of the store.
    pub async fn set_rollout_org(
        &self,
        id: i64,
        org: &str,
        state: RolloutOrgState,
        at: i64,
        detail: Option<&str>,
    ) -> Result<(), StoreError> {
        let (org, detail) = (org.to_owned(), detail.map(str::to_owned));
        self.write(move |conn| {
            // One statement: the check that the rollout has not ended and the write are atomic.
            let changed = conn
                .prepare_cached(
                    "UPDATE rollout_orgs SET state = ?3, at = ?4, detail = ?5 WHERE rollout = ?1 AND org = ?2
                     AND EXISTS (SELECT 1 FROM rollouts WHERE id = ?1 AND state <> 'done')",
                )?
                .execute(params![id, org, state.as_str(), at, detail])?;
            if changed == 1 { Ok(()) } else { Err(StoreError::UnknownRollout) }
        })
        .await
    }

    /// The rollout that is `active` or `halted` (at most one, checklist 6), or `None`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn open_rollout(&self) -> Result<Option<RolloutRow>, StoreError> {
        self.read(|conn| {
            let row = conn
                .prepare_cached("SELECT id, binary, state, parallel, started_at, ended_at, detail FROM rollouts WHERE state <> 'done'")?
                .query_row([], |row| Ok(rollout_from_row(row)))
                .optional()?;
            row.transpose()
        })
        .await
    }

    /// Ends the running operation `id` with the state `state` at `at` and the note `detail`, and sets the binary of its
    /// org to `binary` (`None`: the default binary), in one transaction (9-3 ruling 30: `orgs.binary` changes only with
    /// the end of a move to the binary or of a pre-open copy).
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidBinary`] (then nothing is written), [`StoreError::UnknownOperation`], or a failure of the
    /// store.
    pub async fn end_operation_with_binary(
        &self,
        id: i64,
        state: &str,
        at: i64,
        detail: Option<&str>,
        binary: Option<&str>,
    ) -> Result<(), StoreError> {
        if binary.is_some_and(|name| !is_binary_name(name)) {
            return Err(StoreError::InvalidBinary);
        }
        let (state, detail, binary) = (state.to_owned(), detail.map(str::to_owned), binary.map(str::to_owned));
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let changed = tx
                .prepare_cached("UPDATE operations SET state = ?2, ended_at = ?3, detail = ?4 WHERE id = ?1 AND ended_at IS NULL")?
                .execute(params![id, state, at, detail])?;
            if changed != 1 {
                return Err(StoreError::UnknownOperation);
            }
            tx.prepare_cached("UPDATE orgs SET binary = ?2 WHERE id = (SELECT org FROM operations WHERE id = ?1)")?
                .execute(params![id, binary])?;
            tx.prepare_cached(OPERATION_EVENT)?.execute(params![id, "operation_ended", at])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Sets the state of the ended operation `id` from `from` to `to` (the first open after a pre-open copy, 9-3 ruling
    /// 31); true when the row had the state `from`.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn set_ended_operation_state(&self, id: i64, from: &str, to: &str) -> Result<bool, StoreError> {
        let (from, to) = (from.to_owned(), to.to_owned());
        self.write(move |conn| {
            let changed = conn
                .prepare_cached("UPDATE operations SET state = ?3 WHERE id = ?1 AND state = ?2 AND ended_at IS NOT NULL")?
                .execute(params![id, from, to])?;
            Ok(changed == 1)
        })
        .await
    }

    /// The `synchronous` setting of the writer connection (2 is `FULL`), for the test of ruling 4.
    ///
    /// # Errors
    ///
    /// A failure of the store.
    #[cfg(feature = "test-support")]
    pub async fn writer_synchronous(&self) -> Result<i64, StoreError> {
        self.write(|conn| Ok(conn.query_row("PRAGMA synchronous", [], |row| row.get(0))?)).await
    }

    /// The next `count` reads of the mail domains of one org (`mail_domains_of`) fail with [`StoreError::Closed`] (a
    /// fault of the tests); a read of its host names, and of the mail domains of each org, does not fail.
    #[cfg(feature = "test-support")]
    pub fn fail_mail_domain_reads_of_org(&self, count: usize) {
        self.failing_name_reads.store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// The counts so far of the reads of each whole list: the orgs, the host names, the mail domains.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn list_reads(&self) -> [usize; 3] {
        std::array::from_fn(|list| self.list_reads[list].load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Counts a read of the whole list `list` ([`Store::list_reads`]).
    #[cfg(feature = "test-support")]
    fn count_list_read(&self, list: usize) {
        self.list_reads[list].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// True when this read of the mail domains of one org must fail (and counts it).
    #[cfg(feature = "test-support")]
    fn take_failing_name_read(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.failing_name_reads.try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok()
    }

    /// From now on (`on`), or no longer, each delete of a row of `hostnames` fails (a fault of the tests): a temporary
    /// trigger of the writer connection.
    ///
    /// # Errors
    /// A failure of the store.
    #[cfg(feature = "test-support")]
    pub async fn fail_hostname_deletes(&self, on: bool) -> Result<(), StoreError> {
        self.write(move |conn| {
            let sql = if on {
                "CREATE TEMP TRIGGER IF NOT EXISTS fault_hostname_delete BEFORE DELETE ON hostnames \
                 BEGIN SELECT RAISE(ABORT, 'a fault of the tests'); END"
            } else {
                "DROP TRIGGER IF EXISTS temp.fault_hostname_delete"
            };
            conn.execute_batch(sql)?;
            Ok(())
        })
        .await
    }

    /// From now on (`on`), or no longer, each delete of a row of `mail_domains` fails (a fault of the tests).
    ///
    /// # Errors
    /// A failure of the store.
    #[cfg(feature = "test-support")]
    pub async fn fail_mail_domain_deletes(&self, on: bool) -> Result<(), StoreError> {
        self.write(move |conn| {
            let sql = if on {
                "CREATE TEMP TRIGGER IF NOT EXISTS fault_mail_domain_delete BEFORE DELETE ON mail_domains \
                 BEGIN SELECT RAISE(ABORT, 'a fault of the tests'); END"
            } else {
                "DROP TRIGGER IF EXISTS temp.fault_mail_domain_delete"
            };
            conn.execute_batch(sql)?;
            Ok(())
        })
        .await
    }
}

/// Makes the store file with mode 0600 when it is absent, and refuses a link or another kind of file at `path`.
fn make_file(path: &Path) -> Result<(), StoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(()),
        Ok(_) => Err(StoreError::NotAFile(path.to_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // `create_new` does not follow a link that appears at the path in between: the create then fails.
            OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
            Ok(())
        }
        Err(error) => Err(StoreError::Io(error)),
    }
}

/// Checks the schema version of the writer connection, and writes the schema into a new file, in one transaction.
fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        0 => {
            let tables: i64 = tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
            if tables != 0 {
                return Err(StoreError::Foreign);
            }
            tx.execute_batch(SCHEMA_V3)?;
        }
        STORE_VERSION => {}
        found => return Err(StoreError::UnknownVersion { found }),
    }
    tx.commit()?;
    Ok(())
}

/// An org row of a `SELECT` of the columns of `orgs` in the order of the schema.
fn org_from_row(row: &Row<'_>) -> Result<OrgRow, StoreError> {
    let status: String = row.get(2)?;
    Ok(OrgRow {
        id: row.get(0)?,
        slug: row.get(1)?,
        status: OrgStatus::parse(&status).ok_or(StoreError::BadRow(status))?,
        plan: row.get(3)?,
        app: row.get(4)?,
        hidden: row.get(5)?,
        build_key: row.get(6)?,
        inputs_hash: row.get(7)?,
        created_at: row.get(8)?,
        purged: row.get(9)?,
        binary: row.get(10)?,
        primary_host: row.get(11)?,
    })
}

/// The static statements of one name table (`hostnames` or `mail_domains`), so that the two tables share one code
/// path with no SQL text built from a variable. Each `SELECT` of a row gives the columns of [`name_from_row`].
struct NameSql {
    /// The holder, state and add time of the row `?1`.
    holder: &'static str,
    /// Deletes the row `?1` of any org.
    delete_name: &'static str,
    /// The count of the rows of the org `?1`.
    count: &'static str,
    /// Inserts the `pending` row `?1` of the org `?2` at `?3`.
    insert: &'static str,
    /// The row `?1`.
    one: &'static str,
    /// The rows of the org `?1`, by name.
    of_org: &'static str,
    /// Each row, by name.
    all: &'static str,
    /// Writes the state `?3`, the check time `?4` and the fails `?5` of the row `?1` of the org `?2`.
    set_state: &'static str,
    /// Deletes the row `?1` of the org `?2`.
    remove: &'static str,
    /// The state and the fails of the row `?1` of the org `?2`.
    state_of: &'static str,
    /// The holder of the row `?1`.
    holder_of: &'static str,
    /// Inserts the `verified` row `?1` of the org `?2` at `?3` (a move).
    insert_verified: &'static str,
    /// The names of the rows of the org `?1`, by name.
    names_of_org: &'static str,
    /// Deletes each row of the org `?1`.
    delete_of_org: &'static str,
    /// The kind of the event of a row that became `verified`.
    verified_event: &'static str,
    /// The kind of the event of a row that went back to `pending`.
    lost_event: &'static str,
    /// The kind of the event of the org that lost a row by a move.
    moved_event: &'static str,
}

/// The statements of `hostnames`.
const HOSTNAMES: NameSql = NameSql {
    state_of: "SELECT state, fails FROM hostnames WHERE name = ?1 AND org = ?2",
    holder_of: "SELECT org FROM hostnames WHERE name = ?1",
    insert_verified: "INSERT INTO hostnames (name, org, state, primary_name, added_at, checked_at, verified_at, fails)
                      VALUES (?1, ?2, 'verified', 0, ?3, ?3, ?3, 0)",
    names_of_org: "SELECT name FROM hostnames WHERE org = ?1 ORDER BY name",
    delete_of_org: "DELETE FROM hostnames WHERE org = ?1",
    verified_event: "hostname_verified",
    lost_event: "hostname_lost",
    moved_event: "hostname_moved",
    holder: "SELECT org, state, added_at FROM hostnames WHERE name = ?1",
    delete_name: "DELETE FROM hostnames WHERE name = ?1",
    count: "SELECT count(*) FROM hostnames WHERE org = ?1",
    insert: "INSERT INTO hostnames (name, org, state, primary_name, added_at, checked_at, verified_at, fails)
             VALUES (?1, ?2, 'pending', 0, ?3, NULL, NULL, 0)",
    one: "SELECT name, org, state, primary_name, added_at, checked_at, verified_at, fails FROM hostnames WHERE name = ?1",
    of_org: "SELECT name, org, state, primary_name, added_at, checked_at, verified_at, fails FROM hostnames WHERE org = ?1 ORDER BY name",
    all: "SELECT name, org, state, primary_name, added_at, checked_at, verified_at, fails FROM hostnames ORDER BY name",
    set_state: "UPDATE hostnames SET state = ?3, checked_at = ?4, fails = ?5,
                verified_at = CASE WHEN ?3 = 'verified' THEN (CASE WHEN state = 'verified' THEN verified_at ELSE ?4 END) ELSE NULL END
                WHERE name = ?1 AND org = ?2",
    remove: "DELETE FROM hostnames WHERE name = ?1 AND org = ?2",
};

/// The statements of `mail_domains`. A domain has no primary: its rows give 0 in that column.
const MAIL_DOMAINS: NameSql = NameSql {
    state_of: "SELECT state, fails FROM mail_domains WHERE name = ?1 AND org = ?2",
    holder_of: "SELECT org FROM mail_domains WHERE name = ?1",
    insert_verified: "INSERT INTO mail_domains (name, org, state, added_at, checked_at, verified_at, fails)
                      VALUES (?1, ?2, 'verified', ?3, ?3, ?3, 0)",
    names_of_org: "SELECT name FROM mail_domains WHERE org = ?1 ORDER BY name",
    delete_of_org: "DELETE FROM mail_domains WHERE org = ?1",
    verified_event: "mail_domain_verified",
    lost_event: "mail_domain_lost",
    moved_event: "mail_domain_moved",
    holder: "SELECT org, state, added_at FROM mail_domains WHERE name = ?1",
    delete_name: "DELETE FROM mail_domains WHERE name = ?1",
    count: "SELECT count(*) FROM mail_domains WHERE org = ?1",
    insert: "INSERT INTO mail_domains (name, org, state, added_at, checked_at, verified_at, fails)
             VALUES (?1, ?2, 'pending', ?3, NULL, NULL, 0)",
    one: "SELECT name, org, state, 0, added_at, checked_at, verified_at, fails FROM mail_domains WHERE name = ?1",
    of_org: "SELECT name, org, state, 0, added_at, checked_at, verified_at, fails FROM mail_domains WHERE org = ?1 ORDER BY name",
    all: "SELECT name, org, state, 0, added_at, checked_at, verified_at, fails FROM mail_domains ORDER BY name",
    set_state: "UPDATE mail_domains SET state = ?3, checked_at = ?4, fails = ?5,
                verified_at = CASE WHEN ?3 = 'verified' THEN (CASE WHEN state = 'verified' THEN verified_at ELSE ?4 END) ELSE NULL END
                WHERE name = ?1 AND org = ?2",
    remove: "DELETE FROM mail_domains WHERE name = ?1 AND org = ?2",
};

/// A name row of a `SELECT` of the columns of [`NameSql`].
fn name_from_row(row: &Row<'_>) -> Result<NameRow, StoreError> {
    let state: String = row.get(2)?;
    Ok(NameRow {
        name: row.get(0)?,
        org: row.get(1)?,
        state: NameState::parse(&state).ok_or(StoreError::BadRow(state))?,
        primary: row.get(3)?,
        added_at: row.get(4)?,
        checked_at: row.get(5)?,
        verified_at: row.get(6)?,
        fails: row.get(7)?,
    })
}

/// A rollout row of a `SELECT` of the columns of `rollouts` in the order of the schema.
fn rollout_from_row(row: &Row<'_>) -> Result<RolloutRow, StoreError> {
    let state: String = row.get(2)?;
    Ok(RolloutRow {
        id: row.get(0)?,
        binary: row.get(1)?,
        state: RolloutState::parse(&state).ok_or(StoreError::BadRow(state))?,
        parallel: row.get(3)?,
        started_at: row.get(4)?,
        ended_at: row.get(5)?,
        detail: row.get(6)?,
    })
}

/// A row of `rollout_orgs` of a `SELECT` of its columns in the order of the schema.
fn rollout_org_from_row(row: &Row<'_>) -> Result<RolloutOrgRow, StoreError> {
    let state: String = row.get(2)?;
    Ok(RolloutOrgRow {
        rollout: row.get(0)?,
        org: row.get(1)?,
        state: RolloutOrgState::parse(&state).ok_or(StoreError::BadRow(state))?,
        from_binary: row.get(3)?,
        at: row.get(4)?,
        detail: row.get(5)?,
    })
}

/// `Ok` when an update changed one org, else [`StoreError::UnknownOrg`].
fn one_org(changed: usize) -> Result<(), StoreError> {
    if changed == 1 { Ok(()) } else { Err(StoreError::UnknownOrg) }
}

/// True for the error of a `UNIQUE` index (the slug), not of the primary key.
fn is_unique_violation(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
}

/// True for the error of a `REFERENCES` constraint.
fn is_foreign_key_violation(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY)
}
