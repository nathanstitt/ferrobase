//! The data handles of a Rust package (spec 8.2, 8.3, 8.4; rulings 2-12 and 22 of plan dav-1b): [`PackageData`] reads
//! and writes records as a user or as the system, [`PackageFiles`] stores files, and [`PackageChanges`] watches scopes and
//! reads their changes.
//!
//! Each call of [`PackageData`] and [`PackageChanges`] first checks that the package may address each collection that it
//! names (ruling 9), at the time of the call: (a) what [`PackageAccess::can_address`] allows, with the access of the
//! current pool, and (b) a collection that a data registry value names, when the package that gave the value owns the
//! collection and names this package as a peer. Raw SQL of the package ([`ferrobase_data::package_scope::PackageDb`])
//! does not get (b).
use std::any::Any;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use ferrobase_data::departures::{ScopeChanges, Watch, WatchError};
use ferrobase_data::files::{BlobStream, ByteRange, FileRecord, Files, PutError, PutFile, TempBlob};
use ferrobase_data::package_scope::PackageDb;
use ferrobase_data::{
    AuditLogError, AuditPage, AuditQuery, AuditReader, Authority, CheckOperation, CollectionName, CommitMark, Database, DbError, Decided,
    Expr, Op, OrderTerm, Origin, PackageAccess, PackageName, QueryError, Row, RowId, RowsWithin, Schema, ServerCode, SessionKindValue,
    UserId, Value, WriteError, with_guard_retries,
};
use ferrobase_js::{RegistryDecl, RegistryError, RegistryForm, RegistryValue};

/// The server code of the current pool, as a function: `None` while the server starts or stops (ruling 22).
pub type CodeSource = Arc<dyn Fn() -> Option<Arc<dyn ServerCode>> + Send + Sync>;

/// The reader of the values of the package's own data registries in one pool generation ([`decl_values`]).
pub type EntryReader = Arc<dyn Fn() -> Vec<RegistryValue> + Send + Sync>;

/// The identity of the pool that gave the entry values: a weak reference to it, compared by address. The weak reference
/// keeps the allocation, so no later pool can take the same address while the cache holds it.
pub type EntryOwner = Weak<dyn Any + Send + Sync>;

/// The identity, the generation and the access of the current pool, and the reader of the values of the package's own
/// data registries in that pool (ruling 9). The handles call `values` only when the entry set of (`owner`, `generation`)
/// is not cached, so an address check in a known generation of a known pool reads no registry.
#[derive(Clone)]
pub struct EntryValues {
    /// The pool that gave the values. Each new pool counts its generations from 0, so the generation alone does not name
    /// one pool generation in the process.
    pub owner: EntryOwner,
    /// The number of the generation of the pool, local to `owner`.
    pub generation: u64,
    /// The installed packages and their peers in that generation.
    pub access: Arc<PackageAccess>,
    /// The values of each data registry that the decl of the package declares, each with the package that gave it.
    pub values: EntryReader,
}

/// The entry values of the current pool, as a function: `None` while the server starts or stops (ruling 22).
pub type EntrySource = Arc<dyn Fn() -> Option<EntryValues> + Send + Sync>;

/// What the binary gives `with_data` (ruling 22).
#[derive(Clone)]
pub struct DataParts {
    /// The database.
    pub database: Arc<Database>,
    /// The access of the start, used when no pool exists.
    pub access: Arc<PackageAccess>,
    /// The server code of the current pool.
    pub code: CodeSource,
    /// The entry values of the current pool.
    pub entries: EntrySource,
    /// The files service, when the binary has one.
    pub files: Option<Arc<Files>>,
}

/// One write of a batch.
#[derive(Debug, Clone, PartialEq)]
pub enum DataOp {
    /// Adds a row. The caller gives its `id` (a ULID), as a client does: the handle makes no id.
    Insert {
        /// The address of the collection.
        collection: String,
        /// The whole row, with its `id`.
        row: Row,
    },
    /// Changes some fields of a row.
    Update {
        /// The address of the collection.
        collection: String,
        /// The id of the row.
        id: String,
        /// The fields to change and their new values.
        set: Row,
        /// The `_version` that the caller read; `None`: no check.
        version: Option<i64>,
    },
    /// Removes a row.
    Delete {
        /// The address of the collection.
        collection: String,
        /// The id of the row.
        id: String,
        /// The `_version` that the caller read; `None`: no check.
        version: Option<i64>,
    },
}

/// An event of the audit log of a Rust package ([`PackageData::audit_event`]). The package of the row is the package of
/// the handle, never a value of the input.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditEventInput {
    /// `^[a-z][a-z0-9_.-]{0,63}$`.
    pub kind: String,
    /// The short name of a collection of the package (or its address), stored as its address; `None`: no collection.
    pub collection: Option<String>,
    /// The id of the record that the event is about (1 to 255 bytes); it needs `collection`.
    pub record: Option<String>,
    /// A JSON object of at most 1024 bytes of JSON text.
    pub detail: serde_json::Value,
}

/// A refusal of a read, a write or a check (ruling 7).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DataError {
    /// No row has this id, or the user cannot read it (the same answer: no existence oracle).
    #[error("no such row")]
    NotFound,
    /// A rule or a field write rule refused the write.
    #[error("a rule refused this write")]
    Rule,
    /// A guard or a hook refused the write with the app's code. The core gives no HTTP status for it.
    #[error("a hook refused this write: {code}")]
    Hook {
        /// The app's code.
        code: String,
        /// The field at fault, when one is.
        field: Option<String>,
    },
    /// Server code failed (`server_error`) or did not end in time (`hook_timeout`).
    #[error("server code failed: {code}")]
    HookFailed {
        /// `server_error` or `hook_timeout`.
        code: &'static str,
    },
    /// A row with this id exists, another row holds a unique value, or a restrict relation points to the row.
    #[error("the write conflicts with another row")]
    Conflict,
    /// A value or an argument is not valid: a bad row, an address or an id that does not parse, a collection or a field
    /// that the schema does not have.
    #[error("not valid: {message}")]
    Validation {
        /// The field at fault, when one is.
        field: Option<String>,
        /// What is wrong.
        message: String,
    },
    /// The row is above the store limit of one row (`row_too_large`).
    #[error("too large: {message}")]
    RowTooLarge {
        /// The largest field of the row, when one is known.
        field: Option<String>,
        /// What is wrong.
        message: String,
    },
    /// The row changed after the caller read it.
    #[error("the row changed after it was read")]
    Stale,
    /// A row that a guard read changed before the writer reached the write, in each of the attempts of the write
    /// (`write_conflict`): nothing was written, and the caller can send the write again.
    #[error("a row that a guard read changed before the write")]
    WriteConflict,
    /// The server is busy (no pool, no free runtime, or a stopped read); the caller can try again.
    #[error("the server is busy")]
    Busy,
    /// The package may not address the collection (ruling 9).
    #[error("the package may not address the collection \"{collection}\"")]
    Address {
        /// The address of the collection.
        collection: String,
    },
    /// The database failed.
    #[error("storage: {0}")]
    Storage(String),
    /// The app is in read-only mode (plan 9-1, ruling 14): the write did not run. The caller can send it again later; an
    /// HTTP answer is 503 with `Retry-After: 2`.
    #[error("the app is read-only now")]
    ReadOnly,
    /// The actor that [`PackageData::with_actor`] named is not an enabled, not-deleted user: the write did not run
    /// (`unknown_actor`).
    #[error("the actor of this write is not an enabled, not-deleted user")]
    UnknownActor,
    /// The write named the core collection `audit`, which only the core writes (`audit_read_only`): nothing was written.
    /// An HTTP answer is 403.
    #[error("only the core writes the audit log")]
    AuditReadOnly,
    /// The handle of a route caller whose API token has no `write` scope refused a write (`insufficient_scope`); an HTTP
    /// answer is 403.
    #[error("the token of this caller may not write")]
    Scope,
    /// The changes of the write are over `writes.maxChangeBytes` (`write_too_large`). Nothing was written.
    #[error("{message}")]
    TooLarge {
        /// The count and the cap.
        message: String,
    },
    /// An event of the audit log was refused ([`PackageData::audit_event`]): a bad kind, detail, collection or record
    /// (`audit_event`). Nothing was written.
    #[error("{message}")]
    AuditEvent {
        /// What is wrong.
        message: String,
    },
    /// A read of the audit log was refused ([`PackageData::audit_log`]): `audit_query`, `audit_cursor` or `forbidden`.
    #[error("{message}")]
    Audit {
        /// The code.
        code: &'static str,
        /// What is wrong.
        message: String,
    },
}

impl DataError {
    /// The stable code of the refusal: the code of the core for each kind (ruling 7), `collection_not_addressable` for
    /// `Address`, and the app's code for `Hook`.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            DataError::NotFound => "not_found",
            DataError::Rule => "rule_denied",
            DataError::Hook { code, .. } => code,
            DataError::HookFailed { code } => code,
            DataError::Conflict => "conflict",
            DataError::Validation { .. } => "invalid_row",
            DataError::RowTooLarge { .. } => "row_too_large",
            DataError::Stale => "stale",
            DataError::WriteConflict => "write_conflict",
            DataError::Busy => "server_busy",
            DataError::Address { .. } => "collection_not_addressable",
            DataError::Storage(_) => "storage",
            DataError::ReadOnly => "read_only",
            DataError::UnknownActor => "unknown_actor",
            DataError::AuditReadOnly => "audit_read_only",
            DataError::TooLarge { .. } => "write_too_large",
            DataError::Scope => "insufficient_scope",
            DataError::Audit { code, .. } => code,
            DataError::AuditEvent { .. } => ferrobase_data::AUDIT_EVENT,
        }
    }
}

/// The map of a refused or failed read of the audit log: a read error as [`query_error`], each other refusal `Audit`.
fn audit_error(error: AuditLogError) -> DataError {
    match error {
        AuditLogError::Read(read) => query_error(read),
        other => DataError::Audit { code: other.code(), message: other.to_string() },
    }
}

/// The map of ruling 7, by the code of the core.
fn write_error(error: WriteError) -> DataError {
    match error.code() {
        "rule_denied" => DataError::Rule,
        "rejected" => DataError::Hook { code: error.reason().unwrap_or("rejected").to_string(), field: error.field().map(str::to_string) },
        "hook_timeout" => DataError::HookFailed { code: "hook_timeout" },
        "server_error" => DataError::HookFailed { code: "server_error" },
        "conflict" => DataError::Conflict,
        "invalid_row" | "unknown_collection" => {
            DataError::Validation { field: error.field().map(str::to_string), message: error.to_string() }
        }
        "row_too_large" => DataError::RowTooLarge { field: error.field().map(str::to_string), message: error.to_string() },
        "stale" => DataError::Stale,
        "write_conflict" => DataError::WriteConflict,
        "not_found" => DataError::NotFound,
        "server_busy" => DataError::Busy,
        "read_only" => DataError::ReadOnly,
        "unknown_actor" => DataError::UnknownActor,
        "audit_read_only" => DataError::AuditReadOnly,
        "write_too_large" => DataError::TooLarge { message: error.to_string() },
        ferrobase_data::AUDIT_EVENT => DataError::AuditEvent { message: error.to_string() },
        _ => DataError::Storage(error.to_string()),
    }
}

/// The map of a failed read: a stopped read is busy, a bad argument is `Validation`, the rest is storage.
fn query_error(error: QueryError) -> DataError {
    match error {
        QueryError::Stopped => DataError::Busy,
        QueryError::Storage(_) | QueryError::Internal(_) | QueryError::PackageScope(_) => DataError::Storage(error.to_string()),
        _ => DataError::Validation { field: None, message: error.to_string() },
    }
}

/// The collection of `address`: a text that is not an address is `Validation`.
fn parse_address(address: &str) -> Result<CollectionName, DataError> {
    CollectionName::parse(address).map_err(|error| DataError::Validation { field: None, message: error.to_string() })
}

/// The most strings that the walk of the entries reads for one pool generation (ruling 9 (b)).
const MAX_ENTRY_STRINGS: usize = 10_000;

/// The deepest place of a string in a value that the walk reads: the value itself is depth 1 (ruling 9 (b)).
const MAX_ENTRY_DEPTH: usize = 32;

/// The entry set of one pool generation: the pool, its local generation and the set.
type CachedSet = (EntryOwner, u64, Arc<BTreeSet<CollectionName>>);

/// The set of the collections that the entries of a pool generation name (ruling 9 (b)), keyed by the pool and its local
/// generation (ruling F-key), and the request counter of the writes: one of each for each context, shared by its handles.
#[derive(Default)]
pub(crate) struct EntryCache {
    set: Mutex<Option<CachedSet>>,
    requests: AtomicU64,
}

/// What each handle of a context shares: the package, the parts and the cache of the entry set.
#[derive(Clone)]
struct Reach {
    package: PackageName,
    parts: DataParts,
    cache: Arc<EntryCache>,
}

impl Reach {
    /// The address check of ruling 9, at the time of the call.
    fn check(&self, collection: &CollectionName) -> Result<(), DataError> {
        let given = (self.parts.entries)();
        let access = given.as_ref().map_or_else(|| self.parts.access.clone(), |given| given.access.clone());
        if access.can_address(&self.package, collection.package()) {
            return Ok(());
        }
        match given {
            Some(given) if self.entry_set(&given).contains(collection) => Ok(()),
            _ => Err(DataError::Address { collection: collection.to_string() }),
        }
    }

    /// The address check of ruling 9 with a third answer, for a write guard: `Some(true)` when the package may address
    /// `collection` now, `Some(false)` when it may not, and `None` when no pool runs and the start access does not allow
    /// it (the entries of the registries cannot be read, so the check cannot decide).
    fn decide(&self, collection: &CollectionName) -> Option<bool> {
        match (self.parts.entries)() {
            Some(given) => {
                Some(given.access.can_address(&self.package, collection.package()) || self.entry_set(&given).contains(collection))
            }
            None => self.parts.access.can_address(&self.package, collection.package()).then_some(true),
        }
    }

    /// The parsed address of `address`, after the address check.
    fn address(&self, address: &str) -> Result<CollectionName, DataError> {
        let collection = parse_address(address)?;
        self.check(&collection)?;
        Ok(collection)
    }

    /// The entry set of the pool generation of `given`: computed one time for each (pool, generation). The values are read
    /// only when the set of that pool generation is not cached. The pool is compared by identity, not by its number: a new
    /// pool counts its generations from 0 again.
    fn entry_set(&self, given: &EntryValues) -> Arc<BTreeSet<CollectionName>> {
        let mut cached = self.cache.set.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((owner, generation, set)) = cached.as_ref()
            && Weak::ptr_eq(owner, &given.owner)
            && *generation == given.generation
        {
            return set.clone();
        }
        let values = (given.values)();
        let set = Arc::new(entry_set(&self.package, given, &values, &self.parts.database.schema()));
        *cached = Some((given.owner.clone(), given.generation, set.clone()));
        set
    }
}

/// The collections that `values` (read in the pool of `given`) name for `package` (ruling 9 (b)): a string of a value, at
/// depth 32 or less, that is the address of a collection `C` of the schema, where the package `P` that gave the value owns
/// `C` and names `package` as a required or an optional peer. At most [`MAX_ENTRY_STRINGS`] strings are read.
fn entry_set(package: &PackageName, given: &EntryValues, values: &[RegistryValue], schema: &Schema) -> BTreeSet<CollectionName> {
    let mut set = BTreeSet::new();
    let mut walk = Walk { budget: MAX_ENTRY_STRINGS, cut: false };
    for entry in values {
        let consents =
            given.access.peers(&entry.package).is_some_and(|peers| peers.required.contains(package) || peers.optional.contains(package));
        if !consents {
            continue;
        }
        walk.strings(&entry.value, 1, &mut |text| {
            if let Ok(collection) = CollectionName::parse(text)
                && collection.package() == Some(&entry.package)
                && schema.collections.contains_key(&collection)
            {
                set.insert(collection);
            }
        });
    }
    if walk.cut {
        tracing::warn!(package = %package, generation = given.generation, limit = MAX_ENTRY_STRINGS, "entry_walk_cut");
    }
    set
}

/// The walk of the strings of the entry values, with its budget.
struct Walk {
    budget: usize,
    cut: bool,
}

impl Walk {
    /// Gives each string of `value` (at `depth`) to `found`, while the budget lasts. After the cut the walk visits no more
    /// node.
    fn strings(&mut self, value: &serde_json::Value, depth: usize, found: &mut dyn FnMut(&str)) {
        if self.cut || depth > MAX_ENTRY_DEPTH {
            return;
        }
        match value {
            serde_json::Value::String(text) => {
                if self.budget == 0 {
                    self.cut = true;
                    return;
                }
                self.budget = self.budget.saturating_sub(1);
                found(text);
            }
            serde_json::Value::Array(items) => items.iter().for_each(|item| self.strings(item, depth + 1, found)),
            serde_json::Value::Object(members) => members.values().for_each(|member| self.strings(member, depth + 1, found)),
            _ => {}
        }
    }
}

/// The values of the data registries that `registries` (the decl of a package) declares, read with `read` (for example
/// `PackagePool::registry_data`): what the `values` reader of [`EntryValues`] gives. A function registry is not read. A registry that `read`
/// refuses gives no value and one `warn` line.
pub fn decl_values(registries: &[RegistryDecl], read: impl Fn(&str) -> Result<Vec<RegistryValue>, RegistryError>) -> Vec<RegistryValue> {
    let mut values = Vec::new();
    for registry in registries.iter().filter(|registry| registry.form == RegistryForm::Data) {
        match read(registry.name) {
            Ok(mut more) => values.append(&mut more),
            Err(error) => tracing::warn!(registry = registry.name, %error, "entry_registry_unread"),
        }
    }
    values
}

/// A client write after its checks and its guards: what the writer gets.
struct Ready {
    ops: Vec<Op>,
    expect: Vec<Option<i64>>,
    session: Option<Box<dyn ferrobase_data::HookSession>>,
    decided: Decided,
    origin: Origin,
}

/// The error of one attempt of a write: a refusal before the writer, or the writer's error (a `write_conflict` of it
/// runs the attempt again).
enum Attempt {
    Data(DataError),
    Write(WriteError),
}

/// True for the error of an attempt that the writer refused because a row that the guards read changed.
fn is_conflict(attempt: &Attempt) -> bool {
    matches!(attempt, Attempt::Write(WriteError::WriteConflict { .. }))
}

/// The act-as-user handle (spec 8.2; ruling 2): [`crate::rust_package::PackageContext::as_user`] gives one with the rules
/// of a user, [`crate::rust_package::PackageContext::system`] one with full authority. Its calls block: run them in
/// `spawn_blocking`.
///
/// A read is the read of the core with the handle's authority (ruling 3): a row that the read rule hides is absent, a
/// field that a field read rule hides is absent from the row. A write takes the path of a client write (ruling 4): the
/// server code of the current pool gives a session; with a user, the guards run before the transaction; then one writer
/// command runs the rules, the `before` hooks, the commit and the `after` hooks. With full authority no guard and no rule
/// runs; the hooks run.
#[derive(Clone)]
pub struct PackageData {
    reach: Reach,
    authority: Authority,
    /// The impersonation mark of the caller (`PackageContext::as_caller`): each write carries it in its origin, so that
    /// the core writes the row of `_impersonation_commits` (spec 21). `None` for each other handle.
    mark: Option<CommitMark>,
    /// False for the handle of a caller whose API token has no `write` scope: each write is refused with `Scope`, as
    /// `ctx.db` of a JS route refuses it. True for each other handle.
    may_write: bool,
    /// The database as the package sees it: the scope of the private statements of [`PackageData::batch_also`].
    db: PackageDb,
    /// The user that [`PackageData::with_actor`] named: the actor of the audit rows of each write (`Origin::actor`).
    actor: Option<UserId>,
    /// True for the handle of a route caller with an API token (the caller has scopes). It does not read the audit
    /// log, whatever kind of session its user has: the same two checks as `ctx.db.auditLog` of a JS route.
    token: bool,
}

impl PackageData {
    pub(crate) fn new(package: PackageName, parts: DataParts, cache: Arc<EntryCache>, authority: Authority, db: PackageDb) -> PackageData {
        PackageData { reach: Reach { package, parts, cache }, authority, mark: None, may_write: true, db, actor: None, token: false }
    }

    /// The same handle, whose writes record `user` as their actor in the audit log (design 4.3): for a user's action that
    /// the package does with system authority, as a write of derived rows in the same transaction. The authority and the
    /// rule checks stay those of this handle, never those of `user`. Each write fails with `unknown_actor` (and rolls
    /// back) unless `users` has an enabled, not-deleted row with the id `user`, read in the write transaction.
    #[must_use]
    pub fn with_actor(&self, user: &str) -> PackageData {
        PackageData { actor: Some(UserId::from(user)), ..self.clone() }
    }

    /// The handle of a checked route caller: its impersonation mark goes into each write, and an API token with no `write`
    /// scope (`may_write` false) may not write. `token` is true for a caller with an API token (it has scopes): it does
    /// not read the audit log. `None` (fail closed) when the mark does not fit the user of the handle: a mark goes only
    /// with a user of an impersonation session, and it names that user; such a session always has one.
    pub(crate) fn for_caller(self, mark: Option<CommitMark>, may_write: bool, token: bool) -> Option<PackageData> {
        let impersonation = self.authority.user().filter(|user| user.session.kind == SessionKindValue::Impersonation);
        let fits = match (impersonation, &mark) {
            (Some(user), Some(mark)) => mark.user == user.id,
            (None, None) => true,
            _ => false,
        };
        if !fits {
            tracing::error!("a route caller has a mark that does not fit its user; the data handle is refused");
            return None;
        }
        Some(PackageData { mark, may_write, token, ..self })
    }

    /// A page of the audit log (design `docs/specs/2026-12-22-audit-core-design.md`, section 12), newest first. A handle
    /// of full authority reads each row. A user handle reads as the reader of the users row of its user, read in the read
    /// transaction of the page: a superuser reads each row, a manager the manager view, each other user is `forbidden`.
    /// The handle of a route caller with an API token is `forbidden`, as `ctx.db.auditLog` of a JS route is. A handle of
    /// [`crate::rust_package::PackageContext::as_user`] names a user and no session (the kind `server`): only the users
    /// row counts.
    ///
    /// # Errors
    /// `Audit` (`audit_query`, `audit_cursor`, `forbidden`), `Validation` (a collection that the schema does not have),
    /// `Busy` (a stopped read), `Storage`.
    pub fn audit_log(&self, query: &AuditQuery) -> Result<AuditPage, DataError> {
        let page = match &self.authority {
            Authority::Full => self.database().audit_log(AuditReader::All, query),
            Authority::User(user) => {
                // The handle of a route caller with an API token has the user of the token, of the kind `api_token`, and
                // the token mark: each of the two refuses it.
                // The same list as the manager and superuser branches of the read rule of `audit` (`reads_audit`).
                if self.token || !user.session.kind.reads_audit() {
                    return Err(audit_error(AuditLogError::Forbidden));
                }
                self.database().audit_log_as(user.id.as_str(), query)
            }
        };
        page.map_err(audit_error)
    }

    /// Writes `event` as a row of the audit log (`op` `event`) in a commit of its own (a `PackageData` has no open
    /// transaction), with the package of the handle and the actor of the handle: the user that [`PackageData::with_actor`]
    /// named, else the user of a user handle, else `system`. The impersonation mark of a caller handle goes with the
    /// commit. A superuser reads each event; a manager reads an event with no collection or of a collection registered
    /// with `readers: managers`; the readers of a record never read an event.
    ///
    /// # Errors
    /// `AuditEvent` (`audit_event`: a bad kind, detail, collection or record; a collection of another package), `Scope`
    /// (a caller whose token cannot write), `UnknownActor`, `ReadOnly`, `Busy`, `Storage`. Nothing is written.
    pub fn audit_event(&self, event: AuditEventInput) -> Result<(), DataError> {
        if !self.may_write {
            return Err(DataError::Scope);
        }
        let AuditEventInput { kind, collection, record, detail } = event;
        let event = ferrobase_data::AuditEvent::new(&self.reach.package, &kind, collection.as_deref(), record.as_deref(), detail)
            .map_err(write_error)?;
        let number = self.reach.cache.requests.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let request_id = format!("{}:{number}", self.reach.package);
        let origin =
            Origin { mark: self.mark.clone(), actor: self.actor.clone(), ..Origin::new(request_id, self.authority.user().cloned()) };
        self.database().write_events(origin, vec![event], None).map(|_| ()).map_err(write_error)
    }

    /// The same handle with no write: each write is refused with `Scope`. The handle of a write guard of a Rust package
    /// (`crate::package_guard`) is one, so that a guard cannot write (a write would wait for the writer, which can be
    /// the thread of the guard).
    pub(crate) fn read_only(self) -> PackageData {
        PackageData { may_write: false, ..self }
    }

    /// Whether the package of the handle may address `collection` now (ruling 9): its own, a peer's, or one that a data
    /// registry value names for it. `None` when no pool runs and the start access does not allow it: the registry entries
    /// cannot be read, so the answer is not known (a write guard then fails closed).
    pub(crate) fn may_address(&self, collection: &CollectionName) -> Option<bool> {
        self.reach.decide(collection)
    }

    /// [`PackageData::batch`] and the statements `also` of the package on its own tables, in one transaction (fix round 2
    /// of Task 7 of plan dav-2): the ops run as the handle's authority (the rules, the guards and the hooks of a client
    /// write), then `also` runs in the scope of the package, which holds it to the package's own private tables (no
    /// collection: a raw statement on one would skip the rules and the hooks of the write; static SQL with bound values),
    /// then the commit. All of it commits or none of it.
    ///
    /// `also` answers `Ok(value)` to commit, or `Err(reason)` to refuse: the whole write then rolls back, and the reason
    /// comes back as `Ok(Err(reason))`. A statement that fails or that the scope refuses rolls the write back too, and is
    /// the error of the call (`Storage`; a refusal of the scope names `package_scope`). A refusal of the scope wins over a
    /// reason that `also` gave after it ignored the refused statement.
    ///
    /// # Errors
    /// Each refusal of ruling 7 (as [`PackageData::batch`]); `Storage` for a failure or a refusal of `also`.
    pub fn batch_also<T: Send + 'static, R: Send + 'static>(
        &self,
        ops: Vec<DataOp>,
        also: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<Result<T, R>, WriteError> + Send + 'static,
    ) -> Result<Result<(Vec<Row>, T), R>, DataError> {
        // A refusal of `also` must roll the ops back, so it is an error on the writer; the reason comes out on this
        // channel, which only that path writes.
        let (refused_tx, refused_rx) = std::sync::mpsc::channel();
        let job = self.db.scoped(move |tx| match also(tx)? {
            Ok(value) => Ok(value),
            Err(reason) => {
                let _ = refused_tx.send(reason);
                Err(WriteError::ServerError("the also step of the write refused it".into()))
            }
        });
        // One step for all attempts: the writer takes it out only after the check of the guarded rows, so an attempt
        // that gets `write_conflict` leaves it for the next one, and it runs at most one time.
        let job = ferrobase_data::WriteAlso::step(job);
        let answer = with_guard_retries(is_conflict, |_| {
            let ready = self.ready(ops.clone()).map_err(Attempt::Data)?;
            self.database()
                .write_checked_also(&self.authority, ready.origin, (ready.ops, ready.expect), (ready.session, ready.decided), &job)
                .map_err(Attempt::Write)
        });
        let answer = match answer {
            Ok(answer) => Ok(answer),
            Err(Attempt::Data(error)) => return Err(error),
            Err(Attempt::Write(error)) => Err(error),
        };
        match answer {
            Ok((written, value)) => Ok(Ok((written.records, value))),
            // The refusal of the scope is the first refusal: the reason of the step comes after it.
            Err(error @ WriteError::PackageScope(_)) => Err(write_error(error)),
            Err(error) => match refused_rx.try_recv() {
                Ok(reason) => Ok(Err(reason)),
                Err(_) => Err(write_error(error)),
            },
        }
    }

    fn database(&self) -> &Database {
        &self.reach.parts.database
    }

    /// The row `id` of `collection` as the handle may read it; `None` for no row and for a row that the read rule hides.
    ///
    /// # Errors
    /// `Address`, `Validation`, `Busy` (a stopped read), `Storage`.
    pub fn get(&self, collection: &str, id: &str) -> Result<Option<Row>, DataError> {
        let collection = self.reach.address(collection)?;
        self.database().get_record(&self.authority, &collection, &RowId::from(id)).map_err(query_error)
    }

    /// The definition of `collection` in the schema: its fields, its indexes and its rules; `None` when the schema has no such
    /// collection. It follows the address check of the handle, so a collection that the package may not address is `Address`.
    ///
    /// # Errors
    /// `Address`, `Validation` (an address that does not parse).
    pub fn collection_def(&self, collection: &str) -> Result<Option<ferrobase_data::schema::Collection>, DataError> {
        let collection = self.reach.address(collection)?;
        Ok(self.database().schema().collections.get(&collection).cloned())
    }

    /// The rows of `collection` that match `filter`, in `order`, at most `limit`, as the handle may read them.
    ///
    /// # Errors
    /// `Address`, `Validation` (also a bad filter or order), `Busy` (a stopped read), `Storage`.
    pub fn find(&self, collection: &str, filter: Option<&Expr>, order: &[OrderTerm], limit: Option<usize>) -> Result<Vec<Row>, DataError> {
        let collection = self.reach.address(collection)?;
        self.database().find_records(&self.authority, &collection, filter, order, limit).map_err(query_error)
    }

    /// `find` with a byte bound (`Database::find_records_within`), with the address check of `find`.
    ///
    /// # Errors
    /// `Address`, `Validation` (also a bad filter, order or limit), `Busy` (a stopped read), `Storage`.
    pub fn find_within(
        &self,
        collection: &str,
        filter: Option<&Expr>,
        order: &[OrderTerm],
        limit: usize,
        max_bytes: std::num::NonZeroU64,
    ) -> Result<RowsWithin, DataError> {
        let collection = self.reach.address(collection)?;
        self.database().find_records_within(&self.authority, &collection, filter, order, limit, max_bytes).map_err(query_error)
    }

    /// Inserts `row`, which holds its `id`; gives the stored row.
    ///
    /// # Errors
    /// Each refusal of ruling 7; `Busy` when no pool exists.
    pub fn insert(&self, collection: &str, row: Row) -> Result<Row, DataError> {
        self.one(DataOp::Insert { collection: collection.to_string(), row })
    }

    /// Updates the row `id` with `set`; with `version`, only when the row still has that `_version`. Gives the stored row.
    ///
    /// # Errors
    /// Each refusal of ruling 7 (`Stale` for another version); `Busy` when no pool exists.
    pub fn update(&self, collection: &str, id: &str, set: Row, version: Option<i64>) -> Result<Row, DataError> {
        self.one(DataOp::Update { collection: collection.to_string(), id: id.to_string(), set, version })
    }

    /// Deletes the row `id`; with `version`, only when the row still has that `_version`.
    ///
    /// # Errors
    /// Each refusal of ruling 7 (`Stale` for another version); `Busy` when no pool exists.
    pub fn delete(&self, collection: &str, id: &str, version: Option<i64>) -> Result<(), DataError> {
        self.write(vec![DataOp::Delete { collection: collection.to_string(), id: id.to_string(), version }]).map(|_| ())
    }

    /// Writes `ops` in one writer command, all or nothing (ruling 11), with the guards of each op before it. Gives the stored
    /// row of each insert and update, in op order.
    ///
    /// # Errors
    /// Each refusal of ruling 7; `Busy` when no pool exists.
    pub fn batch(&self, ops: Vec<DataOp>) -> Result<Vec<Row>, DataError> {
        self.write(ops)
    }

    /// One insert or update, and its stored row.
    fn one(&self, op: DataOp) -> Result<Row, DataError> {
        self.write(vec![op])?.into_iter().next().ok_or_else(|| DataError::Storage("the write gave no stored row".to_string()))
    }

    /// The path of a client write (ruling 4). A `write_conflict` of the writer (a row that the guards read changed) runs
    /// the guards and the write again, at most `GUARD_ATTEMPTS` attempts in all (plan dav-4, Task 3d).
    fn write(&self, data_ops: Vec<DataOp>) -> Result<Vec<Row>, DataError> {
        let written = with_guard_retries(is_conflict, |_| {
            let ready = self.ready(data_ops.clone()).map_err(Attempt::Data)?;
            self.database()
                .write_checked(&self.authority, ready.origin, ready.ops, ready.expect, ready.session, ready.decided)
                .map_err(Attempt::Write)
        });
        match written {
            Ok(written) => Ok(written.records),
            Err(Attempt::Data(error)) => Err(error),
            Err(Attempt::Write(error)) => Err(write_error(error)),
        }
    }

    /// The parts of a client write before the writer gets it: the address check of each op, the session of the current
    /// pool, and the guards of a user's write, which run before the transaction (ruling 4).
    fn ready(&self, data_ops: Vec<DataOp>) -> Result<Ready, DataError> {
        if !self.may_write {
            return Err(DataError::Scope);
        }
        let mut ops = Vec::with_capacity(data_ops.len());
        let mut expect = Vec::with_capacity(data_ops.len());
        for op in data_ops {
            let (op, version) = match op {
                DataOp::Insert { collection, row } => (Op::Insert { collection: self.reach.address(&collection)?, row }, None),
                DataOp::Update { collection, id, set, version } => {
                    (Op::Update { collection: self.reach.address(&collection)?, id: RowId::from(id), set }, version)
                }
                DataOp::Delete { collection, id, version } => {
                    (Op::Delete { collection: self.reach.address(&collection)?, id: RowId::from(id) }, version)
                }
            };
            ops.push(op);
            expect.push(version);
        }
        // A write needs the hooks of the current pool; with no pool the write is busy (ruling 5).
        let current = (self.reach.parts.code)().ok_or(DataError::Busy)?;
        // The code of this write is read one time, as the hub does (fact D7): its session and its guards are of one
        // generation, and the writer refuses the write (`server_busy`) when another generation is live when it runs.
        let pinned = current.pinned();
        let (code, generation): (&dyn ServerCode, Option<u64>) = match &pinned {
            Some((pinned, generation)) => (pinned.as_ref(), Some(*generation)),
            None => (current.as_ref(), None),
        };
        let mut decided = Decided::generation(generation);
        let mut session = code.session(&ops).map_err(|_| DataError::Busy)?;
        let number = self.reach.cache.requests.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let request_id = format!("{}:{number}", self.reach.package);
        // A write of server code (a Rust package): the source `Server`.
        let origin =
            Origin { mark: self.mark.clone(), actor: self.actor.clone(), ..Origin::new(request_id, self.authority.user().cloned()) };
        // The JS guards (with a session), then the guards of the Rust packages (plan dav-4, Task 3c), only for a user.
        let guards = self.database().write_guards();
        if let Authority::User(user) = &self.authority
            && (session.is_some() || guards.covers(&ops))
        {
            // The guards get `old` by the batch rule (`Database::guard_read`): the row as the earlier ops of the batch on
            // that id left it, else the stored row as the user knows it; `None` for no row and for a hidden row (no
            // existence oracle), and `None` for an insert.
            // A value above its `maxBytes` is refused here, before a guard gets a copy of it.
            self.database().check_max_bytes(&ops).map_err(write_error)?;
            let read = self.database().guard_read(user, &ops, session.as_deref()).map_err(query_error)?;
            if let Some(held) = session.as_mut() {
                code.guard(held.as_mut(), user, &origin, &ops, &read.olds).map_err(write_error)?;
            }
            read.check_guards(user, &origin, &ops).map_err(write_error)?;
            // The writer checks that the rows that the guards read did not change (plan dav-4, Task 3d).
            decided.read = read.read;
            self.database().guards_passed();
        }
        Ok(Ready { ops, expect, session, decided, origin })
    }

    /// The check of `operation` for the handle's user (ruling 8): the rules run on a reader and nothing is written. A
    /// `system()` handle passes each rule and reads no row.
    fn check(&self, collection: &str, operation: CheckOperation, record: &Row, set: Option<&Row>) -> Result<bool, DataError> {
        let collection = self.reach.address(collection)?;
        let Authority::User(user) = &self.authority else { return Ok(true) };
        self.database().check(user, operation, &collection, record, set).map_err(write_error)
    }

    /// Whether the handle may read the row `id`: for a user, `false` also for no row. A `system()` handle gives `true` after
    /// the address check and reads no row, so it gives `true` also for no row.
    ///
    /// # Errors
    /// `Address`, `Validation` (a bad id), `Busy`, `Storage`.
    pub fn can_read(&self, collection: &str, id: &str) -> Result<bool, DataError> {
        self.check(collection, CheckOperation::Read, &id_row(id), None)
    }

    /// Whether the handle may insert `row`.
    ///
    /// # Errors
    /// `Address`, `Validation`, `Busy`, `Storage`.
    pub fn can_create(&self, collection: &str, row: &Row) -> Result<bool, DataError> {
        self.check(collection, CheckOperation::Create, row, None)
    }

    /// Whether the handle may update the row `id` with `set`: for a user, `false` also for no row and for a row that it
    /// cannot read. A `system()` handle gives `true` after the address check and reads no row, so it gives `true` also for
    /// no row.
    ///
    /// # Errors
    /// `Address`, `Validation` (a bad id, `set` with an `id`), `Busy`, `Storage`.
    pub fn can_update(&self, collection: &str, id: &str, set: &Row) -> Result<bool, DataError> {
        self.check(collection, CheckOperation::Update, &id_row(id), Some(set))
    }

    /// Whether the handle may delete the row `id`: for a user, `false` also for no row and for a row that it cannot read. A
    /// `system()` handle gives `true` after the address check and reads no row, so it gives `true` also for no row.
    ///
    /// # Errors
    /// `Address`, `Validation` (a bad id), `Busy`, `Storage`.
    pub fn can_delete(&self, collection: &str, id: &str) -> Result<bool, DataError> {
        self.check(collection, CheckOperation::Delete, &id_row(id), None)
    }
}

/// A record with the id `id` only: a check reads the stored row by it.
fn id_row(id: &str) -> Row {
    Row::from([("id".to_string(), Value::Text(id.to_string()))])
}

/// The files service for a package (spec 8.3).
#[derive(Clone)]
pub struct PackageFiles(pub(crate) Arc<Files>);

impl PackageFiles {
    /// The handle of the files service `files`: the seed run gives it to the context of a seed (plan mail-2, ruling 32).
    #[must_use]
    pub fn new(files: Arc<Files>) -> PackageFiles {
        PackageFiles(files)
    }

    /// Stores an upload with the limit `min(limit, files.maxUploadMb)` (ruling 12): the caller gives the `maxBytes` of its
    /// field as `limit`. The new file is unattached until a row names it.
    ///
    /// # Errors
    /// [`PutError`], also `NoSpace` when the disk or the quota of the store is full.
    pub async fn put(
        &self,
        owner: Option<&UserId>,
        name: &str,
        claimed_type: Option<&str>,
        body: tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>,
        limit: Option<u64>,
    ) -> Result<FileRecord, PutError> {
        self.0.put_limited(PutFile { owner, name, claimed_type }, body, limit).await
    }

    /// The row of a file. The call blocks (a reader): run it in `spawn_blocking`.
    ///
    /// # Errors
    /// The database failed.
    pub fn get(&self, id: &str) -> Result<Option<FileRecord>, DbError> {
        self.0.get(id)
    }

    /// Opens the bytes of a file, or one range of them.
    ///
    /// # Errors
    /// The blob cannot be opened.
    pub async fn open(&self, record: &FileRecord, range: Option<ByteRange>) -> std::io::Result<BlobStream> {
        self.0.open_blob(record, range).await
    }

    /// A new unattached row of the blob of `record`, with a new id (ruling 12). The call blocks (the writer): run it in
    /// `spawn_blocking`.
    ///
    /// # Errors
    /// `not_found` when the source row is gone; `storage`.
    pub fn duplicate(&self, record: &FileRecord) -> Result<FileRecord, DbError> {
        self.0.duplicate(record)
    }

    /// As [`PackageFiles::duplicate`], but the new row is `owner`'s (plan dav-2, Task 9): the attach check of a write as a
    /// user takes only a file of that user, so a COPY as a user needs a file of the user. The call blocks (the writer):
    /// run it in `spawn_blocking`.
    ///
    /// # Errors
    /// `not_found` when the source row is gone; `storage`.
    pub fn duplicate_for(&self, record: &FileRecord, owner: &UserId) -> Result<FileRecord, DbError> {
        self.0.duplicate_for(record, owner)
    }

    /// A new temp file in the temp area of the files root (`<root>/tmp`, `Files::temp_area`): a random name, mode 0600,
    /// open for writes (plan mail-3, owner answer Q1: the spool of an SMTP transaction). The drop of the [`TempBlob`]
    /// removes the file, and the start of the files service removes the files that a crash left. The temp area is on the
    /// local disk also when the blobs are in S3.
    ///
    /// # Errors
    /// The random name or the file cannot be made.
    pub async fn temp(&self) -> std::io::Result<(TempBlob, tokio::fs::File)> {
        self.0.temp_area().temp().await
    }
}

/// The change-sequence handle (spec 8.4). Each call checks the address of its collection at the time of the call
/// (ruling 9), also when a watch of the collection is stored. The reads have full authority: a package reads the rows
/// again as the user (`PackageData`) before it shows them. Its calls block: run them in `spawn_blocking`.
#[derive(Clone)]
pub struct PackageChanges {
    reach: Reach,
}

impl PackageChanges {
    pub(crate) fn new(package: PackageName, parts: DataParts, cache: Arc<EntryCache>) -> PackageChanges {
        PackageChanges { reach: Reach { package, parts, cache } }
    }

    /// Replaces the live watches of the package (rulings 15 and 18): each item is (collection, scope column, retention).
    /// All or nothing.
    ///
    /// # Errors
    /// [`WatchError`]: `collection_not_addressable` for a collection that the package may not address, `unknown_collection`
    /// for a text that is not an address, and the refusals of `Database::watch`.
    pub fn watch(&self, watches: Vec<(String, String, std::time::Duration)>) -> Result<(), WatchError> {
        let watches = watches
            .into_iter()
            .map(|(address, scope_column, retention)| {
                let collection = CollectionName::parse(&address).map_err(|_| WatchError::BadAddress(address))?;
                Ok(Watch { collection, scope_column, retention })
            })
            .collect::<Result<Vec<_>, WatchError>>()?;
        self.reach.parts.database.watch(&self.reach.package, watches, &|collection| self.reach.check(collection).is_ok())
    }

    /// The sequence number of the database.
    ///
    /// # Errors
    /// A failed read.
    pub fn newest_seq(&self) -> Result<u64, QueryError> {
        self.reach.parts.database.seq()
    }

    /// The live rows of one scope that changed after `after`, in the order of their sequence numbers (ruling 19), with
    /// the sequence number of the database when the read began. A page never splits one commit: when `limit` ends inside
    /// the rows of one commit, the page holds all of them, so it can pass `limit` by the rows of that commit. `None` reads
    /// from the start, and also lists the rows with `_seq` 0 (written by raw SQL, with no number). With `most`, the page
    /// has at most `most` + 1 rows in all (`Database::scope_changes`): more than `most` rows means the scope is over it.
    ///
    /// # Errors
    /// `Address`, `Validation` (an unknown collection or column), `Busy`, `Storage`.
    pub fn changed(
        &self,
        collection: &str,
        scope_column: &str,
        scope: &str,
        after: Option<u64>,
        limit: usize,
        most: Option<usize>,
    ) -> Result<ScopeChanges, DataError> {
        let collection = self.reach.address(collection)?;
        self.reach.parts.database.scope_changes(&collection, scope_column, &RowId::from(scope), after, limit, most).map_err(query_error)
    }

    /// The rows that left one scope after `after` (ruling 19), in the order of their sequence numbers. A page never splits
    /// one commit, as [`PackageChanges::changed`].
    ///
    /// # Errors
    /// `Address`, `Validation` (an unknown collection or column), `Busy`, `Storage`.
    pub fn departed(
        &self,
        collection: &str,
        scope_column: &str,
        scope: &str,
        after: u64,
        limit: usize,
    ) -> Result<Vec<(RowId, u64)>, DataError> {
        let collection = self.reach.address(collection)?;
        self.reach.parts.database.departed(&collection, scope_column, &RowId::from(scope), after, limit).map_err(query_error)
    }

    /// The largest sequence number of a row or a departure of one scope (ruling 19); 0 when it has none.
    ///
    /// # Errors
    /// `Address`, `Validation` (an unknown collection or column), `Busy`, `Storage`.
    pub fn newest_in_scope(&self, collection: &str, scope_column: &str, scope: &str) -> Result<u64, DataError> {
        let collection = self.reach.address(collection)?;
        self.reach.parts.database.newest_in_scope(&collection, scope_column, &RowId::from(scope)).map_err(query_error)
    }

    /// The horizon of the live watch (collection, scope column) (ruling 16): the highest sequence number whose history can
    /// be missing. Each departure above it is kept, so a token at the horizon is valid and a token below it is not. `None`
    /// when no watch named the pair, when an uninstall deleted the rows of the collection, and when the watch ended: an ended
    /// watch writes no departure, so no token against it is valid.
    ///
    /// # Errors
    /// `Address`, `Validation`, `Busy`, `Storage`.
    pub fn horizon(&self, collection: &str, scope_column: &str) -> Result<Option<u64>, DataError> {
        let collection = self.reach.address(collection)?;
        self.reach.parts.database.horizon_of(&collection, scope_column).map_err(query_error)
    }

    /// The id of the database.
    ///
    /// # Errors
    /// A failed read.
    pub fn database_id(&self) -> Result<u64, QueryError> {
        self.reach.parts.database.database_id()
    }
}

#[cfg(test)]
mod tests {
    //! The cross-check of the mark of a route caller (fix round 2 of Task 1d of plan mail-2): a caller with a mark that
    //! does not fit cannot be made outside the crate, so the check is tested here on `for_caller`.
    use std::collections::{BTreeMap, BTreeSet};

    use ferrobase_data::package_scope::PackageScope;
    use ferrobase_data::{NoServerCode, Options, SessionValues, User, test_id};

    use super::*;

    fn user(name: &str, kind: SessionKindValue) -> User {
        User { id: test_id(name).into(), role: "member".to_owned(), session: SessionValues::of(kind, false) }
    }

    fn mark(user: &str) -> CommitMark {
        CommitMark { session: "s1".to_owned(), actor: test_id("admin").into(), user: test_id(user).into() }
    }

    /// The handle of `user` on `database`.
    fn handle(database: &Arc<Database>, user: User) -> PackageData {
        let database = database.clone();
        let package = PackageName::parse("demo").expect("a name");
        let access = Arc::new(PackageAccess::new(BTreeMap::new()));
        let scope = PackageScope { package: package.clone(), private_tables: BTreeSet::new(), access: access.clone() };
        let parts = DataParts {
            database: database.clone(),
            access,
            code: Arc::new(|| Some(Arc::new(NoServerCode) as Arc<dyn ServerCode>)),
            entries: Arc::new(|| None),
            files: None,
        };
        PackageData::new(package, parts, Arc::new(EntryCache::default()), Authority::User(user), PackageDb::new(database, scope))
    }

    /// A mark that does not fit the user gives no handle: a mark for a user of a sign-in, a mark that names another user,
    /// and an impersonation user with no mark. The twins: the mark of the impersonated user, and a sign-in with no mark.
    #[test]
    fn a_mark_that_does_not_fit_gives_no_handle() {
        let dir = ferrobase_testlog::private_tempdir();
        let database = Arc::new(Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open"));
        let signed_in = || handle(&database, user("ann", SessionKindValue::User));
        let acting = || handle(&database, user("ann", SessionKindValue::Impersonation));
        assert!(signed_in().for_caller(Some(mark("ann")), true, false).is_none(), "a mark of a sign-in");
        assert!(acting().for_caller(Some(mark("bob")), true, false).is_none(), "a mark of another user");
        assert!(acting().for_caller(None, true, false).is_none(), "an impersonation with no mark");
        assert!(acting().for_caller(Some(mark("ann")), true, false).is_some(), "the twin: the mark of the user");
        assert!(signed_in().for_caller(None, true, false).is_some(), "the twin: a sign-in with no mark");
    }

    /// A user handle of the kind `api_token` (the handle of a route caller with an API token) is `forbidden` before any
    /// read of the audit log, also when the check of the reader gives all. The database has no `audit` table, so a read
    /// that starts fails as storage: the twin, a user of a sign-in, gets that error, not `forbidden`.
    #[test]
    fn an_api_token_handle_does_not_read_the_audit_log() {
        let dir = ferrobase_testlog::private_tempdir();
        let database = Arc::new(Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open"));
        database.attach_audit_reader(Arc::new(|_, _| Ok(Some(AuditReader::All))));
        let query = AuditQuery::default();
        let token = handle(&database, user("ann", SessionKindValue::ApiToken));
        assert_eq!(token.audit_log(&query).expect_err("a token kind").code(), "forbidden");
        // A caller with scopes is a token caller, also when its user has the kind `user`.
        let scoped = handle(&database, user("ann", SessionKindValue::User)).for_caller(None, true, true).expect("a handle");
        assert_eq!(scoped.audit_log(&query).expect_err("a token caller").code(), "forbidden");
        let twin = handle(&database, user("ann", SessionKindValue::User)).audit_log(&query).expect_err("no audit table");
        assert_ne!(twin.code(), "forbidden", "{twin:?}");
    }
}
