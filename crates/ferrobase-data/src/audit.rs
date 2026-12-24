//! The record audit log (design `docs/specs/2026-12-22-audit-core-design.md`): the collections that packages register
//! ([`AuditSet`]), and the rows of the core collection `audit` that each commit writes for them, in its own transaction.
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::sync::atomic::AtomicU64;

use rusqlite::{
    Connection,
    hooks::{AuthAction, AuthContext},
};

use crate::{
    database::{Feed, WriteError, write_storage},
    expr::Expr,
    names::{CollectionName, PackageName},
    rule::RowRule,
    scalar::{Row, Value},
    schema::{Collection, Field, FieldType, Schema},
    seed::SeedSource,
    session::{Operation, Origin, RecordChange},
};

/// The code of a refused registration of the audit log.
pub const AUDIT_REGISTRATION: &str = "audit_registration";

/// The most fields of one registration.
pub const MAX_AUDIT_FIELDS: usize = 64;

/// The columns of a row that a registration cannot name: they are not values of the record.
const SYSTEM_COLUMNS: [&str; 4] = ["id", "_seq", "_version", "_doc"];

/// One registration of the audit log, as a package gives it: a Rust `AuditDecl`, or a JS entry of the registry
/// `ferrobase.audit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRegistration {
    /// The package that gives the registration.
    pub package: PackageName,
    /// The short name of a collection of `package`.
    pub collection: String,
    /// The fields to record, in order.
    pub fields: Vec<String>,
    /// The fields whose change is recorded with no value: the old and the new value of each one is the marker
    /// `{"_redacted": true}`.
    pub redact: Vec<String>,
    /// A required relation field of the collection, or `None`.
    pub parent: Option<String>,
    /// Who reads the rows besides the readers of the record and a superuser.
    pub readers: AuditReaders,
}

/// Who reads the audit rows of a registered collection, besides a superuser.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AuditReaders {
    /// Each user who reads the record (or, after its delete, the parent row). The default.
    #[default]
    Rule,
    /// As `Rule`, and also each manager (a role that `auth.managerRoles` and `auth.roles` both have,
    /// [`AuditSet::managers`]), for each row of the collection, also when the record and its parent are gone.
    Managers,
}

impl AuditReaders {
    /// The value of a JS entry: `rule` or `managers`; `None` for each other text.
    #[must_use]
    pub fn parse(text: &str) -> Option<AuditReaders> {
        match text {
            "rule" => Some(AuditReaders::Rule),
            "managers" => Some(AuditReaders::Managers),
            _ => None,
        }
    }
}

/// A refused registration of the audit log (`audit_registration`), with the reason. A name that server code gave is in
/// the reason with its control characters escaped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("audit_registration: {reason}")]
pub struct AuditRegistrationError {
    /// Why the registration is refused.
    pub reason: String,
}

impl AuditRegistrationError {
    /// The code: `audit_registration`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        AUDIT_REGISTRATION
    }
}

/// Who made a change, as an audit row records it in `actor_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    /// A user: a client write, and the server code that acts for its caller.
    User,
    /// Server code that acts for no user.
    System,
    /// The control socket (`ferrobase auth`).
    Cli,
    /// A job or a cron run.
    Job,
}

impl ActorKind {
    /// The stored name: `user`, `system`, `cli` or `job`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::User => "user",
            ActorKind::System => "system",
            ActorKind::Cli => "cli",
            ActorKind::Job => "job",
        }
    }
}

/// The actor of a commit: its kind, and the user id for [`ActorKind::User`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditActor {
    /// The kind.
    pub kind: ActorKind,
    /// The user id for `User`; `None` otherwise.
    pub user: Option<String>,
    /// True when server code named the user (`Origin::actor`): the commit checks it against `users`.
    pub named: bool,
}

impl AuditActor {
    /// The actor of a write of `origin`: the user that server code named (`Origin::actor`), else the caller, else the
    /// kind of the origin (`Origin::kind`; `user` with no id is `system`). An impersonated write has the target as its
    /// caller, so it records the target.
    #[must_use]
    pub fn of(origin: &Origin) -> AuditActor {
        if let Some(actor) = &origin.actor {
            return AuditActor { kind: ActorKind::User, user: Some(actor.as_str().to_string()), named: true };
        }
        match (&origin.caller, origin.kind) {
            (Some(caller), _) => AuditActor { kind: ActorKind::User, user: Some(caller.id.as_str().to_string()), named: false },
            (None, ActorKind::User) => AuditActor { kind: ActorKind::System, user: None, named: false },
            (None, kind) => AuditActor { kind, user: None, named: false },
        }
    }
}

/// Refuses a commit whose actor server code named (`Origin::actor`) when `users` has no row with its id, or the row is
/// disabled or deleted: `unknown_actor`. It runs in the write transaction, so a disable or a delete that commits first
/// is seen.
pub(crate) fn check_actor(conn: &Connection, actor: &AuditActor) -> Result<(), WriteError> {
    let (true, Some(id)) = (actor.named, &actor.user) else {
        return Ok(());
    };
    let state: Option<(bool, bool)> = conn
        .query_row("SELECT disabled, deleted FROM users WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?)))
        .map(Some)
        .or_else(|error| if error == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(error) })
        .map_err(write_storage)?;
    match state {
        Some((false, false)) => Ok(()),
        _ => Err(WriteError::UnknownActor(id.clone())),
    }
}

/// The short name of the built-in collection of the audit log.
pub const AUDIT_COLLECTION: &str = "audit";

/// The `op` of an event row of a package (the other ops are those of a record row: `create`, `update`, `delete`).
pub const AUDIT_EVENT_OP: &str = "event";

/// True when `text` is a kind of an event: `^[a-z][a-z0-9_.-]{0,63}$`.
#[must_use]
pub fn is_event_kind(text: &str) -> bool {
    let bytes = text.as_bytes();
    matches!(bytes.first(), Some(b'a'..=b'z'))
        && bytes.len() <= 64
        && bytes.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

/// True when `name` is the built-in collection `audit`.
#[must_use]
pub fn is_audit(name: &CollectionName) -> bool {
    name.package().is_none() && name.short() == AUDIT_COLLECTION
}

/// The code of a refused event of a package (`audit_event`): a bad kind, detail, collection or record, or too many events
/// in one commit.
pub const AUDIT_EVENT: &str = "audit_event";

/// The most events in one commit.
pub const MAX_AUDIT_EVENTS: usize = 64;

/// The most bytes of the JSON text of the detail of an event.
pub const MAX_EVENT_DETAIL_BYTES: usize = 1024;

/// The most bytes of the record id of an event.
pub const MAX_EVENT_RECORD_BYTES: usize = 255;

/// One event of a package for the audit log: a row with `op = 'event'` that the commit of its write writes, with the
/// `_seq`, the time and the actor of that commit, `changes` and `parent` null. Only server code makes one
/// ([`AuditEvent::new`]): `db.audit.event` of JS, `PackageData::audit_event` of Rust. No client message reaches it.
///
/// The fields are private: each value passed the checks of [`AuditEvent::new`], and the writer checks the collection
/// against its own schema when the event joins a commit.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditEvent {
    kind: String,
    collection: Option<CollectionName>,
    record: Option<String>,
    detail: serde_json::Value,
    package: PackageName,
}

impl AuditEvent {
    /// The event `kind` of the package `package` (the package of the calling server code, never a value of the caller),
    /// with `detail`, and with the collection and the record that it is about.
    ///
    /// - `kind` matches `^[a-z][a-z0-9_.-]{0,63}$`.
    /// - `detail` is a JSON object whose text is at most [`MAX_EVENT_DETAIL_BYTES`] bytes.
    /// - `collection` is the short name of a collection of `package` (or its full address `<package>/<short>`); it is
    ///   stored as its address. An address of another package, and a collection of a built-in package, are refused.
    /// - `record` is 1 to [`MAX_EVENT_RECORD_BYTES`] bytes, and needs `collection`.
    ///
    /// # Errors
    ///
    /// `audit_event` ([`WriteError::AuditEvent`]) for the first check that fails.
    pub fn new(
        package: &PackageName,
        kind: &str,
        collection: Option<&str>,
        record: Option<&str>,
        detail: serde_json::Value,
    ) -> Result<AuditEvent, WriteError> {
        let refuse = |reason: String| Err(WriteError::AuditEvent(reason));
        if !is_event_kind(kind) {
            return refuse(format!("the kind {kind:?} of an event does not match ^[a-z][a-z0-9_.-]{{0,63}}$"));
        }
        if !detail.is_object() {
            return refuse("the detail of an event is a JSON object".to_string());
        }
        let bytes = detail.to_string().len();
        if bytes > MAX_EVENT_DETAIL_BYTES {
            return refuse(format!("the detail of an event is {bytes} bytes of JSON; the most is {MAX_EVENT_DETAIL_BYTES}"));
        }
        let collection = collection.map(|text| event_collection(package, text)).transpose()?;
        if let Some(record) = record {
            if record.is_empty() || record.len() > MAX_EVENT_RECORD_BYTES {
                return refuse(format!("the record of an event is 1 to {MAX_EVENT_RECORD_BYTES} bytes"));
            }
            if collection.is_none() {
                return refuse("the record of an event needs its collection".to_string());
            }
        }
        Ok(AuditEvent { kind: kind.to_string(), collection, record: record.map(str::to_string), detail, package: package.clone() })
    }

    /// The kind.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The collection that the event is about, as its address.
    #[must_use]
    pub fn collection(&self) -> Option<&CollectionName> {
        self.collection.as_ref()
    }

    /// The record that the event is about.
    #[must_use]
    pub fn record(&self) -> Option<&str> {
        self.record.as_deref()
    }

    /// The detail: a JSON object.
    #[must_use]
    pub fn detail(&self) -> &serde_json::Value {
        &self.detail
    }

    /// The package of the server code that made the event.
    #[must_use]
    pub fn package(&self) -> &PackageName {
        &self.package
    }

    /// The check of the writer, against its own schema: the collection of the event is a collection of the schema.
    pub(crate) fn check_in(&self, schema: &Schema) -> Result<(), WriteError> {
        match &self.collection {
            Some(collection) if !schema.collections.contains_key(collection) => {
                Err(WriteError::AuditEvent(format!("the package {} has no collection {collection}", self.package)))
            }
            _ => Ok(()),
        }
    }
}

/// The collection of an event of `package` from the text that server code gave: a short name of `package`, or its full
/// address. The address of a collection of another package is refused, and so is each collection of a built-in package:
/// an event names only its own package's collections.
fn event_collection(package: &PackageName, text: &str) -> Result<CollectionName, WriteError> {
    let refuse = |reason: String| WriteError::AuditEvent(reason);
    if package.is_builtin() {
        return Err(refuse(format!("an event of the built-in package names no collection; it named {text:?}")));
    }
    let parsed = if text.contains('/') { CollectionName::parse(text) } else { CollectionName::new(package, text) };
    let collection = parsed.map_err(|_| refuse(format!("{text:?} is not the name of a collection of the package {package}")))?;
    if collection.package() != Some(package) {
        return Err(refuse(format!("an event of the package {package} cannot name {collection}, a collection of another package")));
    }
    Ok(collection)
}

/// The code of a refused write of `audit` (design 4.4): only the core writes the audit log. The whole write rolls back.
pub const AUDIT_READ_ONLY: &str = "audit_read_only";

/// The message of a refused write of `audit`. It starts with [`AUDIT_READ_ONLY`]: each path that reads the text of a
/// refusal of the authorizer (raw SQL, the SQL of a Rust package) gives that code ([`is_read_only_refusal`]).
pub(crate) const READ_ONLY_MESSAGE: &str =
    "audit_read_only: only the core writes the audit log; a client, server code and a package read it and never write it";

/// True when `message` is the text of a refused write of `audit`.
pub(crate) fn is_read_only_refusal(message: &str) -> bool {
    message.starts_with(AUDIT_READ_ONLY)
}

thread_local! {
    /// The number of live [`AuditPass`] values of this thread. Only the writer connection writes rows, on its own thread,
    /// and SQLite asks the authorizer on the thread that prepares the statement.
    static PASSES: Cell<u32> = const { Cell::new(0) };
}

/// While it lives, the authorizer of each connection lets a statement that this thread prepares write `audit`. Only the
/// core holds one, around fixed statements of its own: the audit writer ([`write_rows`]), the stamp of an audit row only
/// as a fallback (a row without the number of the commit, or of an id that the batch deleted first), one step of the
/// retention trim ([`trim_step`]), the uninstall of a package (`uninstall::uninstall_on`), around its delete of the rows
/// of the package, and the delete of the rows of a collection that a package migration dropped
/// (`uninstall::delete_audit_rows_on`). No statement of a caller (raw SQL, an `also` step, a package, a hook)
/// runs while one lives, so none of them can reach the table. A statement prepared while it lives keeps its pass, so no
/// holder puts its statement in a statement cache: other code that prepared the same text would find it there.
pub(crate) struct AuditPass {
    // The count is of this thread: the value must be dropped on it.
    _thread: PhantomData<*const ()>,
}

impl AuditPass {
    pub(crate) fn enter() -> AuditPass {
        PASSES.with(|passes| passes.set(passes.get().saturating_add(1)));
        AuditPass { _thread: PhantomData }
    }
}

impl Drop for AuditPass {
    fn drop(&mut self) {
        PASSES.with(|passes| passes.set(passes.get().saturating_sub(1)));
    }
}

thread_local! {
    /// True when the layer refused a statement of this thread since the last [`clear_refusal`]. A caller can ignore the
    /// error of a refused statement (an `also` step that drops the result, server code that catches the error in a
    /// transaction): the writer reads this at the commit ([`take_refusal`]) and fails the whole write.
    static REFUSED: Cell<bool> = const { Cell::new(false) };
}

/// Forgets an earlier refusal of this thread: the writer calls it when a write transaction begins.
pub(crate) fn clear_refusal() {
    REFUSED.with(|refused| refused.set(false));
}

/// True when the layer refused a statement of this thread since the last [`clear_refusal`]; it clears the mark.
pub(crate) fn take_refusal() -> bool {
    REFUSED.with(|refused| refused.replace(false))
}

/// The layer of the authorizer chain of each connection ([`crate::authorizer::install`]) that keeps the audit log
/// read-only (design 4.4). With no [`AuditPass`] on the thread it refuses, for a table named `audit` in any database and
/// any letter case:
/// - each insert, update and delete of its rows, also inside a trigger (a trigger that a package migration made on its
///   own table, plan risk R7) and inside a foreign-key action;
/// - a drop or an alter (a rename, then a delete of the renamed rows, then a rename back) of the table, and a trigger
///   made or dropped on it: SQLite compiles the body of a trigger on `audit` into the audit writer's insert, while the
///   writer holds its pass;
/// - a TEMP table or a view with the name, which an unqualified `audit` would find first.
///
/// It refuses nothing else: the core migration makes the table and its indexes. Each refusal marks the thread
/// ([`take_refusal`]).
pub(crate) fn read_only_layer() -> crate::authorizer::Layer {
    Box::new(move |context: &AuthContext<'_>| {
        let audit = |table: &str| table.eq_ignore_ascii_case(AUDIT_COLLECTION);
        let guarded = match context.action {
            AuthAction::Insert { table_name }
            | AuthAction::Update { table_name, .. }
            | AuthAction::Delete { table_name }
            | AuthAction::DropTable { table_name }
            | AuthAction::DropTempTable { table_name }
            | AuthAction::AlterTable { table_name, .. }
            | AuthAction::CreateTrigger { table_name, .. }
            | AuthAction::CreateTempTrigger { table_name, .. }
            | AuthAction::DropTrigger { table_name, .. }
            | AuthAction::DropTempTrigger { table_name, .. }
            | AuthAction::CreateTempTable { table_name }
            | AuthAction::CreateView { view_name: table_name, .. }
            | AuthAction::CreateTempView { view_name: table_name, .. } => audit(table_name),
            _ => false,
        };
        if guarded && PASSES.with(Cell::get) == 0 {
            REFUSED.with(|refused| refused.set(true));
            return Err(READ_ONLY_MESSAGE.to_string());
        }
        Ok(())
    })
}

/// The statement of one step of the age cut of the retention trim (design 6): at most `?2` rows older than `?1` (ms),
/// oldest first, found through the index on (`at`, `_seq`), which gives that order with no sort. An event row (no
/// record) goes by age as a record row does. The table is a constant.
const TRIM_AGE: &str = "DELETE FROM \"audit\" WHERE \"id\" IN (
    SELECT \"id\" FROM \"audit\" WHERE \"at\" < ?1 ORDER BY \"at\", \"_seq\" LIMIT ?2
)";

/// The page of the per-record cap (design 6): at most `?3` rows after the watermark (`?1`, `?2`), in the order of
/// (`_seq`, rowid), through the index on `_seq`. Only the (collection, record) of a row is read; an event row can have
/// null in either, and the cap skips it (it is not a row of a record). An event that names a record has both, and it
/// counts in the one cap of that record with its record rows (controller ruling): many events of one record push out the
/// oldest rows of its history. The table is a constant.
const CAP_PAGE: &str = "SELECT \"_seq\", rowid, \"collection\", \"record\" FROM \"audit\"
    WHERE \"_seq\" > ?1 OR (\"_seq\" = ?1 AND rowid > ?2) ORDER BY \"_seq\", rowid LIMIT ?3";

/// The rows of one record, through the index range on (collection, record, at). The table is a constant.
const CAP_COUNT: &str = "SELECT count(*) FROM \"audit\" WHERE \"collection\" = ?1 AND \"record\" = ?2";

/// At most `?3` rows of one record past its newest `?4`, newest by `at` and then by commit order (`_seq`, rowid), newest
/// of them first. The id does not break a tie of `at`: its random part puts two rows of one millisecond in either order,
/// and the cap could then keep the older row. The table is a constant.
const CAP_DELETE: &str = "DELETE FROM \"audit\" WHERE \"id\" IN (
    SELECT \"id\" FROM \"audit\" WHERE \"collection\" = ?1 AND \"record\" = ?2
    ORDER BY \"at\" DESC, \"_seq\" DESC, rowid DESC LIMIT ?3 OFFSET ?4
)";

/// The place in the order of (`_seq`, rowid) of `audit` up to which the per-record cap has checked each record. The
/// default is before the first row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Watermark {
    /// The `_seq` of the last row that was checked.
    pub seq: i64,
    /// The rowid of the last row that was checked.
    pub rowid: i64,
}

/// Which rows one step of the retention trim deletes (design 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimCut {
    /// The rows older than `before` (ms), oldest first.
    Age {
        /// A row with an earlier `at` goes.
        before: i64,
    },
    /// The records of the rows after `after` (one page of at most `limit` rows): the rows of each past its newest `keep`,
    /// newest by `at` and then by commit order (`_seq`, rowid). A record gets more rows only by an insert, which has a new `_seq`, so a record with
    /// no row after the watermark is not over the cap of a run before.
    Cap {
        /// The watermark of the run before.
        after: Watermark,
        /// The rows of each record that stay.
        keep: u32,
    },
}

/// What one step of the trim did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrimStep {
    /// The rows that it deleted.
    pub deleted: usize,
    /// The records whose rows it counted (the cap only).
    pub examined: usize,
    /// The new watermark of the cap: the end of the page when each record of the page is done, else the watermark that
    /// the step got. The age cut gives the default.
    pub through: Watermark,
    /// True when another step of the same cut can find more: the step deleted `limit` rows, or its page was full.
    pub more: bool,
}

/// One step of the retention trim of the audit log, for the `also` step of a [`crate::Database::system_write`] (design
/// 6): it deletes at most `limit` rows of `cut`. The cap reads at most `limit` rows of its page and counts each record
/// of them once, so the work of a step is bounded by `limit`, not by the table. The deletes are captured, so each
/// subscriber drops the rows and each row leaves a tombstone. It is the one way for code outside the data layer to remove
/// audit rows: fixed statements, the deletes under an `AuditPass`, with their values bound.
///
/// # Errors
///
/// `storage` when a statement fails.
pub fn trim_step(tx: &rusqlite::Transaction<'_>, cut: TrimCut, limit: u32) -> Result<TrimStep, WriteError> {
    let storage = |e: rusqlite::Error| write_storage(format!("a trim step of audit: {e}"));
    let full = usize::try_from(limit).unwrap_or(usize::MAX);
    match cut {
        TrimCut::Age { before } => {
            let _pass = AuditPass::enter();
            let deleted = tx.execute(TRIM_AGE, rusqlite::params![before, limit]).map_err(storage)?;
            Ok(TrimStep { deleted, more: deleted >= full, ..TrimStep::default() })
        }
        TrimCut::Cap { after, keep } => cap_step(tx, after, keep, limit).map_err(storage),
    }
}

/// The cap of one page (see [`TrimCut::Cap`]).
fn cap_step(tx: &rusqlite::Transaction<'_>, after: Watermark, keep: u32, limit: u32) -> rusqlite::Result<TrimStep> {
    let mut page = tx.prepare(CAP_PAGE)?;
    let rows = page
        .query_map(rusqlite::params![after.seq, after.rowid, limit], |row| {
            Ok((Watermark { seq: row.get(0)?, rowid: row.get(1)? }, row.get::<_, Option<String>>(2)?, row.get::<_, Option<String>>(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(page);
    let full = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut step = TrimStep { through: after, more: rows.len() >= full, ..TrimStep::default() };
    let mut seen = BTreeSet::new();
    let mut count = tx.prepare(CAP_COUNT)?;
    for (_, collection, record) in &rows {
        // An event row with no collection or no record is not a row of a record: no cap counts it. It still moves the
        // watermark (the page is read in full), and the age cut removes it.
        let (Some(collection), Some(record)) = (collection, record) else { continue };
        if !seen.insert((collection.as_str(), record.as_str())) {
            continue;
        }
        step.examined += 1;
        let rows_of: i64 = count.query_row(rusqlite::params![collection, record], |row| row.get(0))?;
        let over = usize::try_from(rows_of.saturating_sub(i64::from(keep))).unwrap_or(0);
        if over == 0 {
            continue;
        }
        let budget = full.saturating_sub(step.deleted);
        let take = over.min(budget);
        let deleted = {
            let _pass = AuditPass::enter();
            tx.execute(CAP_DELETE, rusqlite::params![collection, record, i64::try_from(take).unwrap_or(i64::MAX), keep])?
        };
        step.deleted += deleted;
        if take < over {
            // The budget of the step ran out inside this record: the next step reads the same page again.
            step.more = true;
            return Ok(step);
        }
    }
    if let Some((last, _, _)) = rows.last() {
        step.through = *last;
    }
    Ok(step)
}

/// The most bytes of the JSON text of one recorded value. A longer value is stored as `{"_truncated": <bytes>}`.
pub const MAX_VALUE_BYTES: usize = 1024;

/// The statement that writes one audit row. The tables are constants, never values. It writes the final `_seq` (`?10`,
/// the number of the commit) and `_version` at once, so the stamping pass of the commit has nothing to do for the row
/// (`stamp::stamp`), unless the batch deleted the same id first (the pass writes that tombstone later): the `_version`
/// is the one that the pass gives a row that a raw insert made, one above the version of a tombstone of the same id in
/// the collection `?11`, else 1. This saves an update of the row and of its `_seq` index, and a tombstone read in its
/// own statement, in each commit that writes an audit row.
const INSERT: &str = "INSERT INTO \"audit\" (\"id\", \"at\", \"op\", \"collection\", \"record\", \"parent\", \"actor_kind\", \"actor\", \
                      \"changes\", \"_seq\", \"_version\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, \
                      coalesce((SELECT \"version\" FROM \"_tombstones\" WHERE \"collection\" = ?11 AND \"id\" = ?1), 0) + 1)";

/// The statement that writes one event row, as [`INSERT`] writes a record row: `op` is `?3` (`event`, bound), `parent`
/// and `changes` stay null, and `kind`, `detail` and `package` are the values of the event. The tables are constants.
const INSERT_EVENT: &str = "INSERT INTO \"audit\" (\"id\", \"at\", \"op\", \"collection\", \"record\", \"actor_kind\", \"actor\", \
                            \"kind\", \"detail\", \"package\", \"_seq\", \"_version\") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, \
                            ?10, ?11, coalesce((SELECT \"version\" FROM \"_tombstones\" WHERE \"collection\" = ?12 AND \"id\" = ?1), 0) \
                            + 1)";

/// What the audit log records of one registered collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    /// The fields to record, in the order of the registration.
    pub fields: Vec<String>,
    /// The fields whose change is recorded with the marker `{"_redacted": true}` in the place of each value.
    pub redact: Vec<String>,
    /// The relation field whose value each row keeps in `parent`; `None`: no parent.
    pub parent: Option<String>,
    /// Who reads the rows besides the readers of the record and a superuser.
    pub readers: AuditReaders,
}

/// The collections that the audit log records, by collection address. A plain value: the loader of the app builds it
/// from the registrations, and a test builds it directly. It changes only with the schema that holds it.
///
/// It has two parts: the declared entries (the `AuditDecl`s of the Rust packages, which the loader of the app gives) and
/// the provided entries (the JS entries of the registry `ferrobase.audit` of the current server code). A swap of the
/// server code replaces the provided part only ([`Schema::audit_with`]).
///
/// The set also holds the manager roles ([`AuditSet::managers`]): the loader of the app gives them from the start-time
/// auth settings, and each part keeps them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditSet {
    entries: BTreeMap<CollectionName, AuditEntry>,
    /// The collections of `entries` that a JS entry registered.
    provided: BTreeSet<CollectionName>,
    /// The roles of a manager, for the entries with [`AuditReaders::Managers`]. Empty: no user is a manager.
    managers: Vec<String>,
    /// The number of the live generation whose server code gave the provided part (0: the first generation). The writer
    /// refuses to replace the set with a provided part of an older generation ([`Database::install_audit`]).
    ///
    /// [`Database::install_audit`]: crate::Database::install_audit
    stamp: u64,
}

impl AuditSet {
    /// The declared set of `entries`. A second entry of one collection replaces the first; the checks of a registration
    /// ([`AuditSet::checked`]) refuse two entries of one collection.
    #[must_use]
    pub fn new(entries: impl IntoIterator<Item = (CollectionName, AuditEntry)>) -> AuditSet {
        AuditSet { entries: entries.into_iter().collect(), provided: BTreeSet::new(), managers: Vec::new(), stamp: 0 }
    }

    /// The set with `managers` as the roles of a manager. The loader of the app gives the roles that `is_manager` of
    /// auth accepts (`ferrobase_auth::manage::manager_roles`), so the read rule has the one definition of a manager.
    #[must_use]
    pub fn with_managers(self, managers: Vec<String>) -> AuditSet {
        AuditSet { managers, ..self }
    }

    /// The roles of a manager. A user with one of them reads each row of an entry with [`AuditReaders::Managers`].
    #[must_use]
    pub fn managers(&self) -> &[String] {
        &self.managers
    }

    /// The number of the live generation whose server code gave the provided part (0 for a set with no install).
    #[must_use]
    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    /// The declared set of `registrations`, each checked against `schema` (the merged schema of the app).
    ///
    /// # Errors
    ///
    /// `audit_registration` for the first registration that [`AuditSet::add`] refuses.
    pub fn checked(schema: &Schema, registrations: &[AuditRegistration]) -> Result<AuditSet, AuditRegistrationError> {
        let mut set = AuditSet::default();
        for registration in registrations {
            set.add(schema, registration, false)?;
        }
        Ok(set)
    }

    /// Adds `registration`, checked against `schema`: a provided entry when `provided`, else a declared one.
    ///
    /// # Errors
    ///
    /// `audit_registration` when the collection is not a collection of the package (no built-in collection), it is in
    /// the set already, a field is not a field of the collection, is a system column, has a field read rule or is given
    /// two times, a redacted field is not a field of the collection, is a system column, is also in `fields` or is given
    /// two times, the count of the recorded and the redacted fields together is not 1 to 64, or `parent` is not a
    /// required relation field into a collection of the package or a built-in one, is redacted or has a field read
    /// rule. A redacted field may have a field read rule: its rows hold no value of it. A `parent` is refused too when
    /// each signed-in user reads its target (the read rule `{}`) and the collection has a narrower read rule: after a
    /// delete, each user would read the history of a record that the user could not read.
    pub fn add(&mut self, schema: &Schema, registration: &AuditRegistration, provided: bool) -> Result<(), AuditRegistrationError> {
        let (collection, entry) = check_registration(schema, registration)?;
        if self.entries.contains_key(&collection) {
            return Err(AuditRegistrationError { reason: format!("the collection {collection} is registered two times") });
        }
        if provided {
            self.provided.insert(collection.clone());
        }
        self.entries.insert(collection, entry);
        Ok(())
    }

    /// The declared part: the set with no provided entry. It keeps the manager roles.
    #[must_use]
    pub fn declared(&self) -> AuditSet {
        let entries = self.entries.iter().filter(|(name, _)| !self.provided.contains(*name));
        AuditSet {
            entries: entries.map(|(name, entry)| (name.clone(), entry.clone())).collect(),
            provided: BTreeSet::new(),
            managers: self.managers.clone(),
            stamp: 0,
        }
    }

    /// The entry of `collection`, when the audit log records it.
    #[must_use]
    pub fn get(&self, collection: &CollectionName) -> Option<&AuditEntry> {
        self.entries.get(collection)
    }

    /// True when both sets record the same collections with the same entries and have the same manager roles (the stamp
    /// and the parts do not count): the read rule of `audit` allows the same rows under both.
    #[must_use]
    pub fn same_entries(&self, other: &AuditSet) -> bool {
        self.entries == other.entries && self.managers == other.managers
    }

    /// True when the audit log records no collection.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Each registered collection with its entry, in address order.
    pub fn iter(&self) -> impl Iterator<Item = (&CollectionName, &AuditEntry)> {
        self.entries.iter()
    }
}

impl Schema {
    /// The audit set of this schema with `provided` (the JS entries of the current server code) in the place of its
    /// provided part: its declared part stays. Each entry is checked against this schema. `stamp` is the number of the
    /// live generation whose server code gave `provided` ([`AuditSet::stamp`]).
    ///
    /// # Errors
    ///
    /// `audit_registration` for the first entry that [`AuditSet::add`] refuses.
    pub fn audit_with(&self, provided: &[AuditRegistration], stamp: u64) -> Result<AuditSet, AuditRegistrationError> {
        let mut set = AuditSet { stamp, ..self.audit().declared() };
        for registration in provided {
            set.add(self, registration, true)?;
        }
        Ok(set)
    }
}

/// The checks of one registration against `schema` (see [`AuditSet::add`]), and its collection and entry. A relation
/// target that `schema` does not have is a built-in collection only when the schema is the schema of one package alone
/// (`compile_rust`); its read rule is then checked at the start, with the merged schema.
fn check_registration(schema: &Schema, registration: &AuditRegistration) -> Result<(CollectionName, AuditEntry), AuditRegistrationError> {
    let AuditRegistration { package, collection: short, fields, redact, parent, readers } = registration;
    let refuse = |reason: String| AuditRegistrationError { reason };
    // A built-in package registers nothing: `CollectionName::new` would give a built-in collection.
    let owned = CollectionName::new(package, short).ok().filter(|_| !package.is_builtin());
    let Some((collection, audited)) = owned.and_then(|name| schema.collections.get(&name).map(|found| (name, found))) else {
        return Err(refuse(format!("the collection {short:?} is not a collection of the package {package}")));
    };
    let count = fields.len() + redact.len();
    if count == 0 || count > MAX_AUDIT_FIELDS {
        return Err(refuse(format!("the registration of {collection} names {count} fields; it names 1 to {MAX_AUDIT_FIELDS}")));
    }
    let mut seen = BTreeSet::new();
    for field in fields {
        let found = recordable(audited, &collection, field)?;
        if found.read.is_some() {
            return Err(refuse(format!(
                "the field {field:?} of {collection} has a read rule: an audit row has one read rule for all its values"
            )));
        }
        if !seen.insert(field) {
            return Err(refuse(format!("the field {field:?} of {collection} is given two times")));
        }
    }
    let mut hidden = BTreeSet::new();
    for field in redact {
        // A read rule is allowed: a row holds only the marker of a redacted field, never its value.
        recordable(audited, &collection, field)?;
        if seen.contains(field) {
            return Err(refuse(format!("the field {field:?} of {collection} is both recorded and redacted")));
        }
        if !hidden.insert(field) {
            return Err(refuse(format!("the field {field:?} of {collection} is given two times")));
        }
    }
    if let Some(parent) = parent {
        let Some(Field { field_type: FieldType::Relation { target, .. }, required: true, read, .. }) = audited.fields.get(parent) else {
            return Err(refuse(format!("the parent {parent:?} of {collection} is not a required relation field")));
        };
        // Each row keeps the raw value of its parent in the column `parent`, and each reader of the row reads it: a
        // redacted parent or one with a field read rule would show a value that the reader must not see.
        if redact.contains(parent) {
            return Err(refuse(format!("the parent {parent:?} of {collection} is redacted: each reader of a row reads its parent")));
        }
        if read.is_some() {
            return Err(refuse(format!("the parent {parent:?} of {collection} has a read rule: each reader of a row reads its parent")));
        }
        if target.package().is_some_and(|owner| owner != package) {
            return Err(refuse(format!(
                "the parent {parent:?} of {collection} points to {target} of another package; a parent points to its own package or the core"
            )));
        }
        // Controller ruling R-P1: the one proof that is cheap. Any other parent wider than its record is a choice of the
        // package author, and the docs warn of it.
        let wider = schema.collections.get(target).is_some_and(|found| each_user_reads(found.rules.read.as_ref()))
            && !each_user_reads(audited.rules.read.as_ref());
        if wider {
            return Err(refuse(format!(
                "the parent {parent:?} of {collection} is wider than the record: each signed-in user reads {target}"
            )));
        }
    }
    Ok((collection, AuditEntry { fields: fields.clone(), redact: redact.clone(), parent: parent.clone(), readers: *readers }))
}

/// The field `field` of `audited` (the collection `collection`), when a registration can name it: a field of the
/// collection that is not a system column.
fn recordable<'a>(audited: &'a Collection, collection: &CollectionName, field: &str) -> Result<&'a Field, AuditRegistrationError> {
    if SYSTEM_COLUMNS.contains(&field) {
        return Err(AuditRegistrationError { reason: format!("the field {field:?} of {collection} is a system column") });
    }
    audited
        .fields
        .get(field)
        .ok_or_else(|| AuditRegistrationError { reason: format!("the collection {collection} has no field {field:?}") })
}

/// True when a read rule lets each signed-in user read each row: `{}`, or an `_and` of such rules.
fn each_user_reads(rule: Option<&RowRule>) -> bool {
    fn always(expr: &Expr) -> bool {
        matches!(expr, Expr::And(items) if items.iter().all(always))
    }
    matches!(rule, Some(RowRule::Pure(expr)) if always(expr))
}

/// What a commit needs to write its audit rows beside the capture: the schema (the field types of a captured row), the
/// actor of the commit, and the source of the row ids (as for a job id: a seed run makes the same ids at each run).
#[derive(Clone, Copy)]
pub(crate) struct AuditCommit<'a> {
    /// Read for the field types only. The registered collections come from `Feed::audit`, which is the `Schema::audit` of
    /// this same schema: one source.
    pub(crate) schema: &'a Schema,
    pub(crate) actor: &'a AuditActor,
    pub(crate) seed: Option<&'a SeedSource>,
    pub(crate) next_id: &'a AtomicU64,
    /// The events of the commit (`Batch::events`), each checked when it joined the commit; empty for each commit path
    /// that has none.
    pub(crate) events: &'a [AuditEvent],
}

/// One audit row before its insert.
struct AuditRow {
    op: Operation,
    collection: String,
    record: String,
    parent: Option<String>,
    changes: serde_json::Value,
}

/// Writes the audit rows of the commit at the time `at` in the open transaction on `conn`: one row for each record
/// of a registered collection that the transaction left changed in a registered field, and one row for each event of the
/// commit (`AuditCommit::events`), with the `_seq` of the commit `seq`. The inserts run under the raw mark of the
/// capture, so no hook sees them as record changes; they reach the subscribers with the commit.
///
/// # Errors
///
/// `storage` when an insert fails or a value does not convert to JSON text; `storage` with `audit_unrecordable` when a
/// changed row of a registered collection cannot be read (`capture::audit_changes`).
pub(crate) fn write_rows(conn: &Connection, feed: &Feed<'_>, commit: AuditCommit<'_>, seq: i64, at: i64) -> Result<(), WriteError> {
    let mut rows = Vec::new();
    for (collection, entry) in feed.audit.iter() {
        for change in crate::capture::audit_changes(feed, commit.schema, collection)? {
            if let Some(row) = row_of(collection, entry, change)? {
                rows.push(row);
            }
        }
    }
    if rows.is_empty() && commit.events.is_empty() {
        return Ok(());
    }
    let _raw = feed.capture.raw_mark();
    // Only these two fixed inserts run while the pass lives. Each is prepared once for the rows of the commit and never
    // cached: a cached statement keeps the pass that it was prepared with, and later code that prepares the same text
    // would find it and pass the authorizer.
    let _pass = AuditPass::enter();
    let (kind, actor) = (commit.actor.kind.as_str(), commit.actor.user.as_deref());
    if !rows.is_empty() {
        let mut insert = conn.prepare(INSERT).map_err(|e| write_storage(format!("the audit insert cannot be prepared: {e}")))?;
        for row in rows {
            let id = crate::jobs::new_job_id(at, commit.seed, commit.next_id);
            let changes = serde_json::to_string(&row.changes).map_err(|e| write_storage(format!("the changes of an audit row: {e}")))?;
            let params = rusqlite::params![
                id,
                at,
                row.op.as_str(),
                row.collection,
                row.record,
                row.parent,
                kind,
                actor,
                changes,
                seq,
                AUDIT_COLLECTION
            ];
            insert.execute(params).map_err(|e| write_storage(format!("the audit row of {} {}: {e}", row.collection, row.record)))?;
        }
    }
    if commit.events.is_empty() {
        return Ok(());
    }
    let mut insert = conn.prepare(INSERT_EVENT).map_err(|e| write_storage(format!("the audit event insert cannot be prepared: {e}")))?;
    for event in commit.events {
        let id = crate::jobs::new_job_id(at, commit.seed, commit.next_id);
        let collection = event.collection.as_ref().map(ToString::to_string);
        let detail = event.detail.to_string();
        let params = rusqlite::params![
            id,
            at,
            AUDIT_EVENT_OP,
            collection,
            event.record,
            kind,
            actor,
            event.kind,
            detail,
            event.package.as_str(),
            seq,
            AUDIT_COLLECTION
        ];
        insert.execute(params).map_err(|e| write_storage(format!("the audit event {} of {}: {e}", event.kind, event.package)))?;
    }
    Ok(())
}

/// The audit row of one change of a record of `collection`; `None` when no registered field changed.
fn row_of(collection: &CollectionName, entry: &AuditEntry, change: RecordChange) -> Result<Option<AuditRow>, WriteError> {
    let RecordChange { operation, id, record, old } = change;
    let mut changes = serde_json::Map::new();
    for field in &entry.fields {
        let before = value_of(old.as_ref(), field);
        let after = value_of(record.as_ref(), field);
        // A delete keeps the last value of each field; a create and an update keep the fields that changed.
        if operation == Operation::Delete || before != after {
            changes.insert(field.clone(), serde_json::Value::Array(vec![recorded(&before)?, recorded(&after)?]));
        }
    }
    for field in &entry.redact {
        // Ruling R4: a create and a delete write the marker for each redacted field, so a row does not show whether its
        // value is null. An update writes it only for a change. The compare is the one of the recorded fields, so a change
        // of a real from 0.0 to -0.0 counts as no change: this is accepted, as it shows nothing of the value.
        let changed = operation != Operation::Update || value_of(old.as_ref(), field) != value_of(record.as_ref(), field);
        if changed {
            changes.insert(field.clone(), redacted());
        }
    }
    if changes.is_empty() {
        return Ok(None);
    }
    // The parent of a deleted record is its last value.
    let parent = entry.parent.as_ref().and_then(|field| match value_of(record.as_ref().or(old.as_ref()), field) {
        Value::Text(text) => Some(text),
        _ => None,
    });
    let record = id.as_str().to_string();
    Ok(Some(AuditRow { op: operation, collection: collection.to_string(), record, parent, changes: changes.into() }))
}

/// The `changes` entry of a redacted field: the marker `{"_redacted": true}` as its old and its new value. It holds no
/// value, no nullness and no length of the field.
fn redacted() -> serde_json::Value {
    serde_json::json!([{ "_redacted": true }, { "_redacted": true }])
}

/// The value of `field` in `row`: null when there is no row or no such field.
fn value_of(row: Option<&Row>, field: &str) -> Value {
    row.and_then(|row| row.get(field)).cloned().unwrap_or(Value::Null)
}

/// The JSON of a recorded value: the value, or `{"_truncated": <bytes>}` when its JSON text is longer than
/// [`MAX_VALUE_BYTES`]. A stored json value counts its stored text, with no parse (ruling R3 of G118).
///
/// # Errors
///
/// `storage` when the value does not convert to JSON.
fn recorded(value: &Value) -> Result<serde_json::Value, WriteError> {
    if let Value::StoredJson(stored) = value
        && stored.text().len() > MAX_VALUE_BYTES
    {
        return Ok(serde_json::json!({ "_truncated": stored.text().len() }));
    }
    let json = serde_json::to_value(value).map_err(|e| write_storage(format!("a value of an audit row does not convert to JSON: {e}")))?;
    let bytes = json.to_string().len();
    Ok(if bytes > MAX_VALUE_BYTES { serde_json::json!({ "_truncated": bytes }) } else { json })
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
