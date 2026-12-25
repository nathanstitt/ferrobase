//! The read API of the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 12): a page of the rows
//! of `audit`, newest first, for a reader that is [`AuditReader::All`] (a superuser, or code of full authority) or
//! [`AuditReader::Managers`] (a manager).
//!
//! The order is `at DESC, _seq DESC, id DESC`. `at` is the writer clock of the commit and `_seq` the number of the
//! commit, so the order of two rows of one commit comes from `id` only. The cursor of a page is the place of its last
//! row, `(at, _seq, id)`; the next page starts strictly after it.
//!
//! Each statement is a constant. The filters that are absent bind a value that lets each row pass, so one statement
//! serves each mix of the filters. The statement is chosen by the index that drives the read:
//! - a record: `(collection, record, at)`;
//! - one or more collections (and each read of a manager): `(collection, at, _seq)`, one statement for each collection,
//!   merged here;
//! - an actor and no collection: `(actor, at, _seq)`;
//! - else `(at, _seq)`.
//!
//! A manager reads the rows of each collection that is registered with `readers: 'managers'`, and the event rows with no
//! collection. A collection of the query that a manager does not read gives no row, not an error.
//!
//! [`Database::audit_log_as`] checks its reader in the read transaction of the page, with the check that the auth crate
//! attaches ([`Database::attach_audit_reader`]): a role change or a disable counts at once.
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use rusqlite::Connection;
use serde::{Serialize, Serializer};

use crate::{
    audit::{AuditReaders, is_event_kind},
    database::{Database, QueryError, storage},
    names::{CollectionName, is_ulid},
    schema::Schema,
    session::DbError,
};

/// The code of a cursor that does not parse.
pub const AUDIT_CURSOR: &str = "audit_cursor";

/// The code of a query that the checks refuse: a limit out of range, too many collections or kinds, a record without
/// exactly one collection, a text that is empty or too long, or `from` at or after `to`.
pub const AUDIT_QUERY: &str = "audit_query";

/// The code of a reader that is not a superuser and not a manager.
pub const FORBIDDEN: &str = "forbidden";

/// The rows of a page when the query gives no limit.
pub const DEFAULT_LIMIT: u32 = 50;

/// The most rows of a page.
pub const MAX_LIMIT: u32 = 200;

/// The most collections of a query.
pub const MAX_COLLECTIONS: usize = 64;

/// The most kinds of a query.
pub const MAX_KINDS: usize = 64;

/// The most ops of a query (a repeated op counts), as in the query of JS: there are 4 ops.
pub const MAX_OPS: usize = 4;

/// The most bytes of the actor and of the record of a query.
pub const MAX_TEXT_BYTES: usize = 255;

/// The `op` of an audit row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AuditOp {
    /// A record was made.
    Create,
    /// A record changed.
    Update,
    /// A record was removed.
    Delete,
    /// An event of a package.
    Event,
}

impl AuditOp {
    /// The stored text: `create`, `update`, `delete` or `event`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AuditOp::Create => "create",
            AuditOp::Update => "update",
            AuditOp::Delete => "delete",
            AuditOp::Event => "event",
        }
    }

    /// The op of `text`; `None` for a text that is not one.
    #[must_use]
    pub fn parse(text: &str) -> Option<AuditOp> {
        match text {
            "create" => Some(AuditOp::Create),
            "update" => Some(AuditOp::Update),
            "delete" => Some(AuditOp::Delete),
            "event" => Some(AuditOp::Event),
            _ => None,
        }
    }
}

/// The place of the last row of a page: `(at, _seq, id)`. Its text is opaque to a caller: give back the `next` of a
/// page as it came.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AuditCursor {
    at: i64,
    seq: i64,
    id: String,
}

impl AuditCursor {
    /// The cursor of `text`, the `next` of an earlier page. The text must be exactly the form that this server writes.
    ///
    /// # Errors
    ///
    /// `audit_cursor` for each other text.
    pub fn parse(text: &str) -> Result<AuditCursor, AuditLogError> {
        let bad = || AuditLogError::Cursor("the cursor is not the next of a page of the audit log".to_string());
        let mut parts = text.split('.');
        let (Some(at), Some(seq), Some(id), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(bad());
        };
        let at: i64 = at.parse().map_err(|_| bad())?;
        let seq: i64 = seq.parse().map_err(|_| bad())?;
        if seq < 0 || !is_ulid(id) {
            return Err(bad());
        }
        let cursor = AuditCursor { at, seq, id: id.to_string() };
        // Only the form that `Display` writes: no sign, no leading zero, no other spelling of the same numbers.
        if cursor.to_string() != text {
            return Err(bad());
        }
        Ok(cursor)
    }

    fn of(key: &Key) -> AuditCursor {
        AuditCursor { at: key.at, seq: key.seq, id: key.id.clone() }
    }
}

impl fmt::Display for AuditCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.at, self.seq, self.id)
    }
}

impl Serialize for AuditCursor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// The filters and the page of a read of the audit log. Each filter that is given must hold for a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditQuery {
    /// Only the rows of this actor (a user id): 1 to [`MAX_TEXT_BYTES`] bytes.
    pub actor: Option<String>,
    /// Only the rows of these collections; empty: each collection, also the events with no collection. At most
    /// [`MAX_COLLECTIONS`].
    pub collections: Vec<CollectionName>,
    /// Only the rows of this record: 1 to [`MAX_TEXT_BYTES`] bytes. It needs exactly one collection.
    pub record: Option<String>,
    /// Only the rows with `at >= from` (ms).
    pub from: Option<i64>,
    /// Only the rows with `at < to` (ms).
    pub to: Option<i64>,
    /// Only the rows of these ops; empty: each op. At most [`MAX_OPS`]; a repeated op has no effect.
    pub ops: Vec<AuditOp>,
    /// Only the event rows of these kinds; empty: each row. At most [`MAX_KINDS`], each a valid kind.
    pub kinds: Vec<String>,
    /// The most rows of the page: 1 to [`MAX_LIMIT`].
    pub limit: u32,
    /// Only the rows after this place: the `next` of the page before.
    pub before: Option<AuditCursor>,
}

impl Default for AuditQuery {
    fn default() -> AuditQuery {
        AuditQuery {
            actor: None,
            collections: Vec::new(),
            record: None,
            from: None,
            to: None,
            ops: Vec::new(),
            kinds: Vec::new(),
            limit: DEFAULT_LIMIT,
            before: None,
        }
    }
}

/// Who reads the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditReader {
    /// Each row: a superuser, and code of full authority.
    All,
    /// The rows of the collections registered with `readers: 'managers'`, and the event rows with no collection.
    Managers,
}

/// One row of `audit`, with each column. `changes` and `detail` are JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuditRow {
    /// The id (a ULID).
    pub id: String,
    /// The writer clock of the commit, in ms.
    pub at: i64,
    /// `create`, `update`, `delete` or `event`.
    pub op: String,
    /// The address of the collection; null for an event with no collection.
    pub collection: Option<String>,
    /// The id of the record; null for an event with no record.
    pub record: Option<String>,
    /// The value of the parent field of the record.
    pub parent: Option<String>,
    /// `user`, `system`, `cli` or `job`.
    pub actor_kind: String,
    /// The user id of the actor, for `user`.
    pub actor: Option<String>,
    /// The changed fields of a record row: `{ field: [old, new] }`.
    pub changes: Option<serde_json::Value>,
    /// The kind of an event row.
    pub kind: Option<String>,
    /// The detail of an event row.
    pub detail: Option<serde_json::Value>,
    /// The package of an event row.
    pub package: Option<String>,
    /// The number of the commit.
    #[serde(rename = "_seq")]
    pub seq: i64,
    /// The version of the row.
    #[serde(rename = "_version")]
    pub version: i64,
}

/// A page of the audit log: its rows, newest first, and the cursor of the next page, or `None` at the end.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AuditPage {
    /// The rows.
    pub rows: Vec<AuditRow>,
    /// The cursor of the next page; `None` when no row comes after this page.
    pub next: Option<AuditCursor>,
}

/// The reader of a user, read in the read transaction of a page from the connection of that transaction: `None` when the
/// user may not read the audit log. The auth crate attaches the one check (`Database::attach_audit_reader`).
pub type AuditReaderCheck = Arc<dyn Fn(&Connection, &str) -> rusqlite::Result<Option<AuditReader>> + Send + Sync>;

/// A refused or failed read of the audit log.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AuditLogError {
    /// The cursor does not parse (`audit_cursor`).
    #[error("audit_cursor: {0}")]
    Cursor(String),
    /// The query does not pass the checks (`audit_query`).
    #[error("audit_query: {0}")]
    Query(String),
    /// The reader is not a superuser and not a manager (`forbidden`).
    #[error("forbidden: only a superuser or a manager reads the audit log")]
    Forbidden,
    /// The read failed, or the query names a collection that the schema does not have.
    #[error(transparent)]
    Read(QueryError),
}

impl AuditLogError {
    /// The code: `audit_cursor`, `audit_query`, `forbidden`, or the code of the read error.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            AuditLogError::Cursor(_) => AUDIT_CURSOR,
            AuditLogError::Query(_) => AUDIT_QUERY,
            AuditLogError::Forbidden => FORBIDDEN,
            AuditLogError::Read(error) => error.code(),
        }
    }
}

impl From<&AuditLogError> for DbError {
    fn from(error: &AuditLogError) -> DbError {
        match error {
            AuditLogError::Read(read) => DbError::from(read),
            _ => DbError { code: error.code(), message: error.to_string(), field: None, reason: None },
        }
    }
}

/// The key of a row (its rowid, then its place in the order) and the table. Each statement of a plan starts with it: a
/// page reads the keys first, and the whole rows only of the keys of the page ([`READ_ROWS`]). A merge of many
/// statements then reads `limit + 1` keys of each, not `limit + 1` whole rows with their JSON (for 20 collections on
/// 1 000 000 rows in the bench `audit_read_bench`: 4.3 ms a page, against 8.3 ms with whole rows).
macro_rules! select {
    () => {
        "SELECT rowid, \"at\", \"_seq\", \"id\" FROM \"audit\" "
    };
}

/// The rows of the rowids of the JSON list `:rowids`; the columns in the order of [`AuditRow`].
const READ_ROWS: &str = "SELECT \"id\", \"at\", \"op\", \"collection\", \"record\", \"parent\", \"actor_kind\", \"actor\", \"changes\", \
     \"kind\", \"detail\", \"package\", \"_seq\", \"_version\" FROM \"audit\" WHERE rowid IN (SELECT value FROM json_each(:rowids))";

/// The key of a row of a plan: its rowid in the read transaction of the page, and its place in the order.
struct Key {
    rowid: i64,
    at: i64,
    seq: i64,
    id: String,
}

/// The terms of each statement after the term of its index: the time range, the place after the cursor, the ops, the
/// kinds, the order and the limit. An absent filter binds a value that lets each row pass (`:ops` and `:kinds` null).
/// `:upper` is the one upper bound of `at` (`Binds::of`).
macro_rules! rest {
    () => {
        " AND \"at\" >= :from AND \"at\" <= :upper \
         AND (\"at\" < :at OR \"_seq\" < :seq OR (\"_seq\" = :seq AND \"id\" < :id)) \
         AND (:ops IS NULL OR \"op\" IN (SELECT value FROM json_each(:ops))) \
         AND (:kinds IS NULL OR \"kind\" IN (SELECT value FROM json_each(:kinds))) \
         ORDER BY \"at\" DESC, \"_seq\" DESC, \"id\" DESC LIMIT :limit"
    };
}

/// The term of the collections that may pass, after the term of an index that is not of a collection. `:collections`
/// null: each collection; else the JSON list of the collections that may pass, and `:nulls` 1 lets an event with no
/// collection pass too.
macro_rules! in_collections {
    () => {
        " AND (:collections IS NULL OR \"collection\" IN (SELECT value FROM json_each(:collections)) \
         OR (:nulls = 1 AND \"collection\" IS NULL))"
    };
}

/// Each row (of the collections of `:collections`), through `(at, _seq, collection, op)`: the index holds the
/// collection and the op, so a row of another collection or op costs a step of the index and no read of the row.
macro_rules! read_all {
    () => {
        concat!(
            select!(),
            "INDEXED BY \"ix_audit:at,_seq,collection,op\" WHERE (:actor IS NULL OR \"actor\" = :actor)",
            in_collections!(),
            rest!()
        )
    };
}

/// Each row of the collections of the JSON list `:collections`, through `(collection, at, _seq, id, op)`. SQLite reads
/// each row of the range of each collection and sorts them: [`Plan::Wide`] runs it only when the count [`COUNT_TOP`]
/// says that few of the rows on top of the range pass. The index holds each column of the key and `op`, so SQLite
/// reads the row only for the term of kinds.
macro_rules! read_in {
    () => {
        concat!(
            select!(),
            "INDEXED BY \"ix_audit:collection,at,_seq,id,op\" WHERE \"collection\" IN (SELECT value FROM json_each(:collections))",
            rest!()
        )
    };
}

/// The count of the rows that pass the collections of `:collections` (and the events with no collection when `:nulls`
/// is 1) and the ops, in the `:scan` newest rows of the range, at most `:limit`. It reads only the index `(at, _seq,
/// collection, op)`, in its order, and stops at `:limit` rows that pass, so it reads what [`READ_ALL`] reads for one
/// page when the count is a page, and at most `:scan` entries.
const COUNT_TOP: &str = "SELECT count(*) FROM (SELECT 1 FROM (SELECT \"collection\", \"op\" FROM \"audit\" \
     INDEXED BY \"ix_audit:at,_seq,collection,op\" WHERE \"at\" >= :from AND \"at\" <= :upper \
     ORDER BY \"at\" DESC, \"_seq\" DESC LIMIT :scan) \
     WHERE (\"collection\" IN (SELECT value FROM json_each(:collections)) OR (:nulls = 1 AND \"collection\" IS NULL)) \
     AND (:ops IS NULL OR \"op\" IN (SELECT value FROM json_each(:ops))) LIMIT :limit)";

/// The rows of one actor (in the collections of `:collections`), through `(actor, at, _seq)`.
macro_rules! read_actor {
    () => {
        concat!(select!(), "INDEXED BY \"ix_audit:actor,at,_seq,collection\" WHERE \"actor\" = :actor", in_collections!(), rest!())
    };
}

/// The rows of one collection (null: the events with no collection), through `(collection, at, _seq, id, op)`: the
/// index gives the full order, and a filter of ops reads no row that it refuses.
macro_rules! read_collection {
    () => {
        concat!(
            select!(),
            "INDEXED BY \"ix_audit:collection,at,_seq,id,op\" WHERE \"collection\" IS :collection AND (:actor IS NULL OR \"actor\" = :actor)",
            rest!()
        )
    };
}

/// The rows of one record, through `(collection, record, at)`.
macro_rules! read_record {
    () => {
        concat!(
            select!(),
            "INDEXED BY \"ix_audit:collection,record,at\" WHERE \"collection\" = :collection AND \"record\" = :record \
             AND (:actor IS NULL OR \"actor\" = :actor)",
            rest!()
        )
    };
}

/// The events of one kind (in the collections of `:collections`), through `(kind, at, _seq)`.
macro_rules! read_kind {
    () => {
        concat!(
            select!(),
            "INDEXED BY \"ix_audit:kind,at,_seq\" WHERE \"kind\" = :kind AND (:actor IS NULL OR \"actor\" = :actor)",
            in_collections!(),
            rest!()
        )
    };
}

const READ_ALL: &str = read_all!();
const READ_IN: &str = read_in!();
const READ_ACTOR: &str = read_actor!();
const READ_COLLECTION: &str = read_collection!();
const READ_RECORD: &str = read_record!();
const READ_KIND: &str = read_kind!();

/// The cursor id of a read with no cursor: above each ULID.
const NO_ID: &str = "~";

/// What one read runs: the statements, each with its index value.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// No row can pass (a manager asked only collections that a manager does not read).
    Empty,
    /// [`READ_ALL`]: each row.
    All,
    /// [`READ_ACTOR`], with the collections that may pass.
    Actor(Passing),
    /// [`READ_COLLECTION`] once for each collection (`None`: the events with no collection), at most
    /// [`MERGE_MAX`].
    Collections(Vec<Option<String>>),
    /// More than [`MERGE_MAX`] collections: [`COUNT_TOP`] counts the rows that pass in the [`WIDE_SCAN`] newest rows.
    /// A page or more: [`READ_ALL`] with the list; else [`READ_IN`] reads them all. `nulls`: the events with no
    /// collection pass too (in [`READ_ALL`], or [`READ_COLLECTION`] with a null collection).
    Wide { collections: Vec<String>, nulls: bool },
    /// [`READ_RECORD`].
    Record(String),
    /// [`READ_KIND`] once for each kind (no kind twice), with the collections that may pass.
    Kinds { kinds: Vec<String>, collections: Passing },
}

/// The collections that may pass a statement with the term `in_collections!`. `None`: each collection; else the
/// collections that may pass (`None` in the list: an event with no collection). An empty list lets no row pass.
type Passing = Option<Vec<Option<String>>>;

/// The most collections that a read merges with one statement for each ([`READ_COLLECTION`]); more go to
/// [`Plan::Wide`].
const MERGE_MAX: usize = 2;

/// The newest rows of the range in which [`Plan::Wide`] looks for a page ([`COUNT_TOP`]). A page in them: [`READ_ALL`]
/// reads at most about these rows. No page in them: the rows that pass are fewer than a page in each `WIDE_SCAN` rows,
/// and [`READ_IN`] reads only the rows of the list.
const WIDE_SCAN: i64 = 5_000;

fn query_error(message: impl Into<String>) -> AuditLogError {
    AuditLogError::Query(message.into())
}

fn text_ok(text: Option<&str>) -> bool {
    text.is_none_or(|text| !text.is_empty() && text.len() <= MAX_TEXT_BYTES)
}

/// The checks of `query`, and the plan of its read for `reader` in `schema`.
fn plan(schema: &Schema, reader: AuditReader, query: &AuditQuery) -> Result<Plan, AuditLogError> {
    if !(1..=MAX_LIMIT).contains(&query.limit) {
        return Err(query_error(format!("limit must be a whole number from 1 to {MAX_LIMIT}")));
    }
    if query.collections.len() > MAX_COLLECTIONS {
        return Err(query_error(format!("a query names at most {MAX_COLLECTIONS} collections")));
    }
    if query.ops.len() > MAX_OPS {
        return Err(query_error(format!("a query names at most {MAX_OPS} ops")));
    }
    if query.kinds.len() > MAX_KINDS {
        return Err(query_error(format!("a query names at most {MAX_KINDS} kinds")));
    }
    if let Some(kind) = query.kinds.iter().find(|kind| !is_event_kind(kind)) {
        let cut: String = kind.chars().take(64).collect();
        return Err(query_error(format!("{cut:?} is not a kind of an event")));
    }
    if !text_ok(query.actor.as_deref()) {
        return Err(query_error(format!("actor must be a user id of 1 to {MAX_TEXT_BYTES} bytes")));
    }
    if !text_ok(query.record.as_deref()) {
        return Err(query_error(format!("record must be a record id of 1 to {MAX_TEXT_BYTES} bytes")));
    }
    if matches!((query.from, query.to), (Some(from), Some(to)) if from >= to) {
        return Err(query_error("from must be before to"));
    }
    if query.record.is_some() && query.collections.len() != 1 {
        return Err(query_error("a query with a record names exactly one collection"));
    }
    if let Some(unknown) = query.collections.iter().find(|name| !schema.collections.contains_key(*name)) {
        return Err(AuditLogError::Read(QueryError::UnknownCollection(unknown.clone())));
    }
    let asked: BTreeSet<String> = query.collections.iter().map(CollectionName::to_string).collect();
    let managed: Option<BTreeSet<String>> = match reader {
        AuditReader::All => None,
        AuditReader::Managers => Some(
            schema.audit().iter().filter(|(_, entry)| entry.readers == AuditReaders::Managers).map(|(name, _)| name.to_string()).collect(),
        ),
    };
    let readable: Vec<String> = match &managed {
        None => asked.iter().cloned().collect(),
        Some(managed) => asked.intersection(managed).cloned().collect(),
    };
    if !asked.is_empty() && readable.is_empty() {
        return Ok(Plan::Empty);
    }
    if query.record.is_some() {
        return Ok(readable.into_iter().next().map_or(Plan::Empty, Plan::Record));
    }
    // A kind is on events only, and few rows can have it: the index of the kind reads only the events of that kind. The
    // index of a collection or of the time would read each row of the range to find them (182 ms for a manager and a
    // kind on 1 000 000 rows in the bench `audit_read_bench`).
    let passing: Passing = match (managed, asked.is_empty()) {
        (_, false) => Some(readable.into_iter().map(Some).collect()),
        (Some(managed), true) => Some(managed.into_iter().map(Some).chain([None]).collect()),
        (None, true) => None,
    };
    if !query.kinds.is_empty() {
        let kinds: BTreeSet<String> = query.kinds.iter().cloned().collect();
        return Ok(Plan::Kinds { kinds: kinds.into_iter().collect(), collections: passing });
    }
    // An actor goes through the index of the actor, with the collections as a term: an actor with few rows in the
    // collections would make the index of each collection read to the end of its range.
    if query.actor.is_some() {
        return Ok(Plan::Actor(passing));
    }
    match passing {
        None => Ok(Plan::All),
        Some(collections) if collections.len() <= MERGE_MAX => Ok(Plan::Collections(collections)),
        Some(collections) => {
            let nulls = collections.contains(&None);
            Ok(Plan::Wide { collections: collections.into_iter().flatten().collect(), nulls })
        }
    }
}

/// The values of `:collections` and `:nulls` for `passing`.
fn passing_binds(passing: &Passing) -> Result<(Option<String>, i64), AuditLogError> {
    // An empty list stays a list (`[]`): no collection passes. Only `None` lets each collection pass.
    let named: Option<Vec<&str>> = passing.as_ref().map(|list| list.iter().filter_map(Option::as_deref).collect());
    let list = named
        .map(|named| serde_json::to_string(&named))
        .transpose()
        .map_err(|error| AuditLogError::Read(QueryError::Internal(error.to_string())))?;
    let nulls = i64::from(passing.as_ref().is_some_and(|list| list.contains(&None)));
    Ok((list, nulls))
}

/// The JSON list of `items`, or null when it is empty (the filter is absent).
fn json_list<T: Serialize>(items: &[T]) -> Result<Option<String>, AuditLogError> {
    if items.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(items).map(Some).map_err(|error| AuditLogError::Read(QueryError::Internal(error.to_string())))
}

/// The JSON value of a stored JSON text.
fn json_of(text: Option<String>) -> rusqlite::Result<Option<serde_json::Value>> {
    text.map(|text| {
        ferrobase_json::from_str(&text)
            .map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error)))
    })
    .transpose()
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditRow> {
    Ok(AuditRow {
        id: row.get(0)?,
        at: row.get(1)?,
        op: row.get(2)?,
        collection: row.get(3)?,
        record: row.get(4)?,
        parent: row.get(5)?,
        actor_kind: row.get(6)?,
        actor: row.get(7)?,
        changes: json_of(row.get(8)?)?,
        kind: row.get(9)?,
        detail: json_of(row.get(10)?)?,
        package: row.get(11)?,
        seq: row.get(12)?,
        version: row.get(13)?,
    })
}

/// The bound values of a statement, by name.
struct Binds {
    actor: Option<String>,
    record: Option<String>,
    from: i64,
    upper: i64,
    at: i64,
    seq: i64,
    id: String,
    ops: Option<String>,
    kinds: Option<String>,
    limit: i64,
}

impl Binds {
    fn of(query: &AuditQuery) -> Result<Binds, AuditLogError> {
        let ops: Vec<&str> = query.ops.iter().map(|op| op.as_str()).collect::<BTreeSet<_>>().into_iter().collect();
        let (at, seq, id) = match &query.before {
            Some(cursor) => (cursor.at, cursor.seq, cursor.id.clone()),
            None => (i64::MAX, i64::MAX, NO_ID.to_string()),
        };
        // One upper bound of `at`: `to` (exclusive) and the cursor (inclusive, the rest of the cursor term decides a tie).
        // With two upper bounds SQLite seeks by one of them only, and a page of one record read each row of the record
        // (23 ms for 6 000 rows, against 0.3 ms with one bound, in the bench `audit_read_bench`).
        let upper = query.to.map_or(i64::MAX, |to| to.saturating_sub(1)).min(at);
        Ok(Binds {
            actor: query.actor.clone(),
            record: query.record.clone(),
            from: query.from.unwrap_or(i64::MIN),
            upper,
            at,
            seq,
            id,
            ops: json_list(&ops)?,
            kinds: json_list(&query.kinds)?,
            // One row more than the page: it tells whether a next page exists.
            limit: i64::from(query.limit) + 1,
        })
    }
}

/// The values of one statement of a plan: the value of its index, and the collections that may pass a read of a kind.
#[derive(Default)]
struct Slot<'a> {
    collection: Option<&'a str>,
    kind: Option<&'a str>,
    /// The JSON list of `:collections` (null: each collection).
    collections: Option<&'a str>,
    /// `:nulls`: 1 when an event with no collection may pass.
    nulls: i64,
}

/// Binds the values of `binds` and `slot` to `statement`: each name that the statement has.
fn bind(statement: &mut rusqlite::Statement<'_>, binds: &Binds, slot: &Slot<'_>) -> rusqlite::Result<()> {
    let values: [(&str, &dyn rusqlite::ToSql); 14] = [
        (":collection", &slot.collection),
        (":kind", &slot.kind),
        (":collections", &slot.collections),
        (":nulls", &slot.nulls),
        (":actor", &binds.actor),
        (":record", &binds.record),
        (":from", &binds.from),
        (":upper", &binds.upper),
        (":at", &binds.at),
        (":seq", &binds.seq),
        (":id", &binds.id),
        (":ops", &binds.ops),
        (":kinds", &binds.kinds),
        (":limit", &binds.limit),
    ];
    for (name, value) in values {
        if let Some(index) = statement.parameter_index(name)? {
            statement.raw_bind_parameter(index, value)?;
        }
    }
    Ok(())
}

/// The keys of `sql`, with the values of `binds` and `slot`.
fn read(conn: &Connection, sql: &str, binds: &Binds, slot: &Slot<'_>) -> rusqlite::Result<Vec<Key>> {
    let mut statement = conn.prepare_cached(sql)?;
    bind(&mut statement, binds, slot)?;
    let mut rows = statement.raw_query();
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(Key { rowid: row.get(0)?, at: row.get(1)?, seq: row.get(2)?, id: row.get(3)? });
    }
    Ok(out)
}

/// The keys of [`Plan::Wide`]: the rows of `collections` (a JSON list), and the events with no collection when `nulls`.
/// The count of the rows that pass in the `scan` newest rows of the range picks the statement. A page or more:
/// [`READ_ALL`] finds the page in about those rows. Else the rows that pass are sparse on top of the range, and through
/// the time a page could read each row of the range to find them (a list of rare collections, or ops that few of its
/// rows have): [`READ_IN`] reads only the rows of the list.
fn wide_keys(conn: &Connection, binds: &Binds, collections: &str, nulls: bool, scan: i64) -> rusqlite::Result<Vec<Key>> {
    let count: i64 = conn.prepare_cached(COUNT_TOP)?.query_row(
        rusqlite::named_params! {
            ":collections": collections, ":nulls": i64::from(nulls), ":from": binds.from, ":upper": binds.upper,
            ":ops": binds.ops, ":scan": scan, ":limit": binds.limit,
        },
        |row| row.get(0),
    )?;
    if count >= binds.limit {
        // The events with no collection pass in the same statement: they make its rows only denser.
        let slot = Slot { collections: Some(collections), nulls: i64::from(nulls), ..Slot::default() };
        return read(conn, READ_ALL, binds, &slot);
    }
    let mut keys = read(conn, READ_IN, binds, &Slot { collections: Some(collections), ..Slot::default() })?;
    if nulls {
        keys.extend(read(conn, READ_COLLECTION, binds, &Slot::default())?);
    }
    Ok(keys)
}

/// The whole rows of `keys`, in their order.
fn rows_of(conn: &Connection, keys: &[Key]) -> Result<Vec<AuditRow>, AuditLogError> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let rowids: Vec<i64> = keys.iter().map(|key| key.rowid).collect();
    let rowids = serde_json::to_string(&rowids).map_err(|error| AuditLogError::Read(QueryError::Internal(error.to_string())))?;
    let failed = |error: rusqlite::Error| AuditLogError::Read(storage(error));
    let mut statement = conn.prepare_cached(READ_ROWS).map_err(failed)?;
    let mut rows = statement.query(rusqlite::named_params! { ":rowids": rowids }).map_err(failed)?;
    let mut out = Vec::with_capacity(keys.len());
    while let Some(row) = rows.next().map_err(failed)? {
        out.push(row_of(row).map_err(failed)?);
    }
    // The page is read in one read transaction, so each key has its row; a missing row is a fault, not a short page.
    if out.len() != keys.len() {
        return Err(AuditLogError::Read(QueryError::Internal("a row of a key of the audit log is gone".to_string())));
    }
    out.sort_by(|a, b| (b.at, b.seq, &b.id).cmp(&(a.at, a.seq, &a.id)));
    Ok(out)
}

/// The page of `plan` on `conn`.
fn page_on(conn: &Connection, plan: &Plan, query: &AuditQuery) -> Result<AuditPage, AuditLogError> {
    page_capped(conn, plan, query, WIDE_SCAN)
}

/// [`page_on`], with `scan` in place of [`WIDE_SCAN`] (a test reads each statement of [`Plan::Wide`] with it).
fn page_capped(conn: &Connection, plan: &Plan, query: &AuditQuery, scan: i64) -> Result<AuditPage, AuditLogError> {
    let binds = Binds::of(query)?;
    let failed = |error: rusqlite::Error| AuditLogError::Read(storage(error));
    // A row with no collection is an event: the writer of a record row (`audit::INSERT`) always writes its collection.
    // With ops that do not hold `event`, no such row passes, and a statement for them would read each of them to find
    // that (each event of the range: 53 ms for a manager and the op `delete` in the bench `audit_read_bench`).
    let events = query.ops.is_empty() || query.ops.contains(&AuditOp::Event);
    let mut keys = match plan {
        Plan::Empty => Vec::new(),
        Plan::All => read(conn, READ_ALL, &binds, &Slot::default()).map_err(failed)?,
        Plan::Actor(passing) => {
            let (list, nulls) = passing_binds(passing)?;
            read(conn, READ_ACTOR, &binds, &Slot { collections: list.as_deref(), nulls, ..Slot::default() }).map_err(failed)?
        }
        Plan::Record(collection) => {
            read(conn, READ_RECORD, &binds, &Slot { collection: Some(collection), ..Slot::default() }).map_err(failed)?
        }
        Plan::Collections(collections) => {
            let mut all = Vec::new();
            for collection in collections.iter().filter(|collection| events || collection.is_some()) {
                let slot = Slot { collection: collection.as_deref(), ..Slot::default() };
                all.extend(read(conn, READ_COLLECTION, &binds, &slot).map_err(failed)?);
            }
            all
        }
        Plan::Wide { collections, nulls } => {
            let list = serde_json::to_string(collections).map_err(|error| AuditLogError::Read(QueryError::Internal(error.to_string())))?;
            wide_keys(conn, &binds, &list, *nulls && events, scan).map_err(failed)?
        }
        Plan::Kinds { kinds, collections } => {
            let (list, nulls) = passing_binds(collections)?;
            let mut all = Vec::new();
            for kind in kinds {
                let slot = Slot { kind: Some(kind), collections: list.as_deref(), nulls, ..Slot::default() };
                all.extend(read(conn, READ_KIND, &binds, &slot).map_err(failed)?);
            }
            all
        }
    };
    // The order of the page, also across the statements of a plan: newest first by (at, _seq, id).
    keys.sort_by(|a, b| (b.at, b.seq, &b.id).cmp(&(a.at, a.seq, &a.id)));
    let limit = usize::try_from(query.limit).unwrap_or(usize::MAX);
    let more = keys.len() > limit;
    keys.truncate(limit);
    let next = if more { keys.last().map(AuditCursor::of) } else { None };
    Ok(AuditPage { rows: rows_of(conn, &keys)?, next })
}

impl Database {
    /// Attaches the check of the reader of a user ([`Database::audit_log_as`]), or replaces the one before. The auth
    /// service attaches it when it opens. With no check, each read of a user is `forbidden`.
    pub fn attach_audit_reader(&self, check: AuditReaderCheck) {
        *self.audit_reader.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(check);
    }

    /// A page of the audit log for `reader`, in one read transaction.
    ///
    /// # Errors
    ///
    /// `audit_query` and `unknown_collection` for a query that the checks refuse, a storage error.
    pub fn audit_log(&self, reader: AuditReader, query: &AuditQuery) -> Result<AuditPage, AuditLogError> {
        let plan = plan(&self.schema(), reader, query)?;
        self.with_reader(|conn| Ok(page_on(conn, &plan, query))).map_err(AuditLogError::Read)?
    }

    /// A page of the audit log for the user `user`: the check of [`Database::attach_audit_reader`] reads the reader from
    /// the row of the user, in the read transaction of the page, so a change of the user counts at once.
    ///
    /// # Errors
    ///
    /// `forbidden` (no superuser and no manager, a disabled or deleted user, or no check attached), and the errors of
    /// [`Database::audit_log`].
    pub fn audit_log_as(&self, user: &str, query: &AuditQuery) -> Result<AuditPage, AuditLogError> {
        let schema = self.schema();
        // The checks of the query first: they need no reader, and no read.
        plan(&schema, AuditReader::All, query)?;
        let check = self.audit_reader.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let Some(check) = check else { return Err(AuditLogError::Forbidden) };
        let user = user.to_string();
        self.with_reader(|conn| {
            let Some(reader) = check(conn, &user).map_err(storage)? else { return Ok(Err(AuditLogError::Forbidden)) };
            Ok(plan(&schema, reader, query).and_then(|plan| page_on(conn, &plan, query)))
        })
        .map_err(AuditLogError::Read)?
    }
}

#[cfg(test)]
#[path = "audit_read_tests.rs"]
mod tests;
