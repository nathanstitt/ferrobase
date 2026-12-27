//! The database primitive of server code (docs/specs/2026-12-06-js-runtime-3-design.md, sections 6.3 to 6.6 and 8.4
//! to 8.6): the requests of the JS half of `ferrobase:server`, their routes, and the writer scope of a call.
//!
//! A request is one JSON text: `{ op, name, view, as, … }`. `op` is `get`, `find`, `write`, `check`, `sql`, `begin`,
//! `commit` or `rollback`; `name` is the name of the primitive for a message; `view` is `global` (the module's `db`),
//! `ctx` (the `db` of the context of a call, and `can` and `authorize` outside a transaction) or `tx` (the handle of a
//! `db.transaction`); `as` is the user of `db.as(user)`, or null. The host does not trust the view: it decides what a
//! request may do from the scope of the call that it serves. A view name can only narrow it (a request of the global
//! `db` is refused in a hook).
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use bytes::Bytes;
use ferrobase_data::{
    AggregateQuery, AuditQuery, AuditReader, Authority, CheckOperation, CollectionName, Cut, Database, DbError, Decided, ExpandPlan,
    FindQuery, GUARD_ATTEMPTS, HookSession, JobChecked, JobCommit, JobWriteKey, KvAnswer, KvOp, Measure, NewJob, Op, OrderTerm, Origin,
    PackageAccess, PackageGrants, PackageName, Piece, QueryError, ReadOptionError, ReadOptions, ReadShape, Row, RowId, Schema, SqlScope,
    SqlValue, TxHandle, TxReply, TxRequest, User, UserRead, Value as RowValue, WriteClaim, WriteKey, Written, condition_from_str,
};
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use crate::package_config::PackageSecretError;
use crate::package_sessions::{AppSessions, CodeMail, EmailProof, MAX_PROOF_CODE_TTL_MS, MailCodeRequest, mail_problem};
use crate::route_call::{CallerGone, RouteIdentity, RouteScope, RouteScopes, ScopeNeed};
use crate::tokens::{self, SignRequest};
use crate::user_reads::UserReads;
use crate::{Lease, Pool, SessionFor};

/// Where a call is, for the route of its requests and for the writer scope (spec 8.6). It is a state of one call.
pub(crate) enum CallScope {
    /// A guard: `ctx.db` reads as the user of the write, through the lease loop. The JS half sends no user (its view
    /// is `ctx`); each `get` and `find` of the guard takes this one, outside a transaction and inside one.
    Guard {
        /// The user of the write.
        user: User,
    },
    /// A `before` or `beforeCommit` hook: `ctx.db` goes to the lease loop, which serves it on the write's transaction.
    Hook,
    /// A seat rule (`hooks.beforeSeat`): it decides from its context only. Each request of the database primitive, of
    /// KV, of `jobs.enqueue`, of a token and of a code is refused with `unavailable_here`; the transaction server of the
    /// call refuses each request too.
    Seat,
    /// The `up` or `down` of the data step of a migration: `ctx.sql` goes to the lease loop, which serves it on the
    /// connection of the migration. The step has no record API, no transaction of its own and no `db`.
    DataStep,
    /// A call on a shared thread, outside a transaction.
    Outside,
    /// The same call inside its `db.transaction`: a request on `tx` goes to the handle. The handle is shared with the
    /// blocking task of the request that runs; the drop of the scope and the end of that task drop it, and the writer
    /// rolls an open transaction back.
    InTransaction {
        /// The open transaction.
        tx: Arc<TxHandle>,
        /// The key of the transaction of a job run, which its commit sends (plan 2, Task 2B).
        key: Option<JobWriteKey>,
        /// A run again at an order number: a create of an id of the run whose row an earlier run made updates it.
        again: bool,
        /// The ids of the creates of the transaction of a job run.
        ids: RunIds,
        /// The caller of a route, when `ctx.db.transaction` began the transaction: each request of it acts for the
        /// caller (the text names the caller, and Rust uses this user). `None` for each other transaction.
        bound: Option<User>,
        /// The publishes of `channels.publish` in the transaction (channel, key, data), in their order: they go to the
        /// channel service after `TxReply::Committed`; a rollback and the drop of the scope drop them (ruling 6 of plan
        /// 2d-2).
        published: Vec<(String, Option<String>, Value)>,
    },
}

/// The ids of the creates of one write of a job run, or of its `db.transaction`, whose id the server made (spec 11.4).
#[derive(Debug, Default)]
pub(crate) struct RunIds {
    /// The ids of the diverged run that replaced the key at the place, not yet taken, in order; `None` for each other
    /// place.
    stored: Option<Vec<(String, String)>>,
    /// The `(collection, id)` of each such create, in order: a key that replaces stores them.
    made: Vec<(String, String)>,
}

impl RunIds {
    /// The ids at the place of `key`, read on a reader connection; none for an own key and for no key.
    async fn at(database: &Arc<Database>, run: Option<&JobRun>, key: Option<&JobWriteKey>) -> Result<RunIds, DbError> {
        let (database, run, key) = (database.clone(), run.cloned(), key.cloned());
        blocking(move || RunIds::read(&database, run.as_ref(), key.as_ref())).await
    }

    /// As [`RunIds::at`], on a blocking thread. It comes before each write at a place, so it also marks the start of the
    /// run (`JobRun::mark_start`) and notes a replaced key.
    fn read(database: &Database, run: Option<&JobRun>, key: Option<&JobWriteKey>) -> Result<RunIds, DbError> {
        let (Some(run), Some(key)) = (run, key.filter(|key| key.number().is_some())) else { return Ok(RunIds::default()) };
        run.mark_start(database)?;
        let stored = database.stored_job_ids(key).map_err(|cause| DbError::from(&cause))?;
        if stored.is_some() {
            run.met_replaced.store(true, Ordering::SeqCst);
        }
        Ok(RunIds { stored, made: Vec::new() })
    }

    /// Gives each create of `ops` at a place of `generated` the next stored id of its collection. Past the stored ids a
    /// create is new work, so it gets a random id (the ruling of 2026-12-10).
    fn take(&mut self, database: &Database, ops: &mut [Op], generated: &[usize]) -> Result<(), DbError> {
        for &place in generated {
            let Some(Op::Insert { collection, row }) = ops.get_mut(place) else { continue };
            let collection = collection.to_string();
            if let Some(stored) = &mut self.stored {
                let id = match stored.iter().position(|(of, _)| *of == collection) {
                    Some(next) => stored.remove(next).1,
                    None => {
                        let mut random = [0_u8; 10];
                        getrandom::fill(&mut random).map_err(|cause| error("server_error", format!("no random bytes: {cause}")))?;
                        ferrobase_data::new_ulid(u64::try_from(database.clock().now_ms()).unwrap_or(0), random)
                    }
                };
                row.insert("id".to_string(), RowValue::Text(id));
            }
            if let Some(RowValue::Text(id)) = row.get("id") {
                self.made.push((collection, id.clone()));
            }
        }
        Ok(())
    }
}

/// The job run of a call (plan 2, Task 2B): the job id, the order number of the next write of the attempt, and whether
/// the run stopped its replay.
#[derive(Clone)]
pub(crate) struct JobRun {
    /// The id of the job (`_jobs.id`).
    pub(crate) id: String,
    /// The order number of the next write: each record write outside a transaction and each `db.transaction` with no
    /// key of its own takes one, in the order in which their requests come.
    next: Arc<AtomicU32>,
    /// True after a divergence (spec 11.4): the write at an order number was another write than the stored one. From
    /// then on a write with no key of its own goes out as a new write that replaces the key of its number.
    /// Holds the place of the first divergence.
    diverged: Arc<OnceLock<u32>>,
    /// The number of the last commit before the run wrote at a place (`mark_start`).
    since: Arc<OnceLock<u64>>,
    /// True when the run read a key that an earlier diverged run replaced.
    met_replaced: Arc<AtomicBool>,
    /// The record of the run when the job is a `yjs.onAppend` trigger.
    pub(crate) trigger: Option<Arc<crate::yjs::TriggerRun>>,
}

impl JobRun {
    /// A run of the job `id` whose writes count from 0.
    pub(crate) fn new(id: String, trigger: Option<Arc<crate::yjs::TriggerRun>>) -> JobRun {
        JobRun { id, next: Arc::default(), diverged: Arc::default(), since: Arc::default(), met_replaced: Arc::default(), trigger }
    }

    /// The key of the next write: the job's own key, or the next order number (an own key takes no number). After a
    /// divergence the key of a number replaces what its place holds, so that it matches the last run that committed.
    fn key(&self, own: Option<WriteKey>) -> Option<JobWriteKey> {
        if let Some(key) = own {
            return Some(JobWriteKey::Own { job: self.id.clone(), key });
        }
        let key = JobWriteKey::Order { job: self.id.clone(), number: self.next.fetch_add(1, Ordering::SeqCst) };
        Some(if self.has_diverged() { key.replacing_place() } else { key })
    }

    /// True after a divergence of the run.
    pub(crate) fn has_diverged(&self) -> bool {
        self.diverged.get().is_some()
    }

    /// True after a divergence of this run, or when the run read a key that an earlier diverged run replaced: a create
    /// of a row that the job made updates it then. The stale keys that the earlier run removed had such rows.
    fn redoes(&self) -> bool {
        self.has_diverged() || self.met_replaced.load(Ordering::SeqCst)
    }

    /// Keeps the number of the last commit before the run writes at its first place: the keys up to it are of earlier
    /// runs. Each look-up of a key calls it, before the write of the key.
    fn mark_start(&self, database: &Database) -> Result<(), DbError> {
        if self.since.get().is_none() {
            let seq = database.seq().map_err(|cause| DbError::from(&cause))?;
            let _first_wins = self.since.set(seq);
        }
        Ok(())
    }

    /// The key that a write sends: one that replaces also removes the stale keys above the place of the divergence.
    fn cut(&self, key: JobWriteKey) -> JobWriteKey {
        let stale = self.diverged.get().zip(self.since.get()).map(|(place, since)| Cut { place: *place, since: *since });
        key.with_cut(stale)
    }

    /// Takes `refusal`, the answer of the write with the key `key`: `key_reused` at an order number is a divergence
    /// (spec 11.4), and gives true: the run stops its replay (the first divergence logs `job_replay_diverged`), and the
    /// write goes out again as a new write that replaces the key at its place (`JobWriteKey::Replace`). A job never
    /// fails because of a key that does not match.
    fn diverges(&self, key: &JobWriteKey, refusal: &DbError) -> bool {
        let Some(number) = key.number() else {
            return false;
        };
        if refusal.code != "key_reused" {
            return false;
        }
        if self.diverged.set(number).is_ok() {
            tracing::warn!(
                job_id = %self.id,
                place = number,
                "job_replay_diverged: a run again of the job made another write at this place; this write and each later write of the run are new writes"
            );
        }
        true
    }
}

/// What the primitives of a call on a shared thread use.
pub(crate) struct Outside {
    /// The attached database.
    pub(crate) database: Arc<Database>,
    /// The pool, for the server sessions and the guards.
    pub(crate) pool: Arc<Pool>,
    /// The origin of the writes of the call.
    pub(crate) origin: Origin,
    /// The end of the call, on the clock of the pool's timer.
    pub(crate) ends: Instant,
    /// The claim of a record write of this request (`Database::write_unless_gone`): the end of the call gives it up,
    /// and waits for the write's answer when the writer began the write first.
    pub(crate) claim: Arc<WriteClaim>,
    /// The job run of the call: its writes have keys. `None` for a call that is not a job run.
    pub(crate) job: Option<JobRun>,
    /// The caller of a route call; `None` for each other call.
    pub(crate) route: Option<RouteScope>,
    /// The package of the request: the package of the natives that made it, else the package of the call.
    pub(crate) package: PackageName,
    /// The installed packages and the peers of each: what the package of the request can address.
    pub(crate) access: Arc<PackageAccess>,
    /// The capabilities of each package, from the generation of the call.
    pub(crate) grants: Arc<PackageGrants>,
    /// The registration table of the generation of the call: the jobs that its code defines.
    pub(crate) registrations: Arc<crate::Registrations>,
    /// The environment and the run of the call when it is a seed (`TopTarget::Seed`); `None` for each other call. The seed
    /// requests of `ctx.put` take them from here, never from the text of the request.
    pub(crate) seed: Option<crate::seed::SeedRunInfo>,
    /// The package and the build id of the call when it is a build hook (`TopTarget::Build`); `None` for each other call.
    /// `build.done` takes them from here, never from the text of the request.
    pub(crate) build: Option<(PackageName, String)>,
    /// The record of the call (`TopCall::seq`): each commit of the call records its sequence here. `None` for a call
    /// that has no record.
    pub(crate) seq: Option<Arc<crate::rpc::CallSeq>>,
    /// The memory limit of the runtime of the call: the route memory of its package for a route call or an `rpc.define`
    /// call of a package with `routeMemoryMb`, else the memory of a call on a shared thread
    /// (`PoolSettings::shared_call_memory_bytes`). It is the cap of a `read.all` of the call (ruling 17 of user-sql-read),
    /// and the call memory that bounds each `get` and `find` (`ReadShape::memory_bytes`, owner answer O3).
    pub(crate) memory_bytes: usize,
}

impl Outside {
    /// The record of the run of a `yjs.onAppend` trigger, when the call is one.
    pub(crate) fn trigger(&self) -> Option<&Arc<crate::yjs::TriggerRun>> {
        self.job.as_ref().and_then(|run| run.trigger.as_ref())
    }

    /// Records the sequence of a commit that the call made (ruling 5).
    fn note_commit(&self, seq: u64) {
        if let Some(record) = &self.seq {
            record.record(seq);
        }
    }
}

/// True when `text` is a request of the database primitive (a JSON object), not a request of `__test`.
pub(crate) fn is_primitive(text: &str) -> bool {
    text.starts_with('{')
}

/// The message of a request of the global `db` while the call holds the writer.
const HOLDS_THE_WRITER: &str = "db is not available while a transaction is open: use ctx.db or tx; the call holds the single writer";

/// The view that a request names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Global,
    Context,
    Transaction,
    /// `ctx.db` of a route: acts for the caller of the route.
    Route,
    /// `ctx.admin.db` of a route: full authority.
    Admin,
}

/// One request of the JS half.
enum Request {
    /// `db.transaction`: the start.
    Begin,
    /// The end of the callback of `db.transaction`.
    Commit,
    /// A throw of the callback of `db.transaction`.
    Rollback,
    /// A request for the database.
    Data(TxRequest),
    /// A request of `tokens` or `codes` (ruling 23): it is no `TxRequest`, because a token touches no table and a code is
    /// never part of a record write.
    Secret(Secret),
    /// `secrets.get` (plan 4b, ruling 15): the secret `key` of the package of the call.
    PackageSecret {
        /// The short key.
        key: String,
    },
    /// `seed.owned` and `seed.mark` (plan 4d, ruling 26) of `ctx.put`: the package is the one of the call, and the environment
    /// and the run are the ones of the attempt, never the JS text's. Only the open transaction of a seed serves it.
    Seed {
        /// True for `seed.mark`, false for `seed.owned`.
        mark: bool,
        /// The collection of the row.
        collection: CollectionName,
        /// The id of the row.
        id: RowId,
    },
    /// `build.done`: the done-mark of a build hook, in its open transaction. Only the call of a build hook is served.
    BuildDone,
    /// `db.auditLog(query)`: a page of the audit log, on a reader. Full authority reads each row; a user reads as the
    /// reader that the users row of that user gives, read in the read transaction of the page (`crate::audit_log`).
    AuditLog {
        /// Who reads.
        authority: Authority,
        /// The checked query.
        query: AuditQuery,
    },
    /// `channels.publish` (plan 2d-2, ruling 5): a message of server code to a channel of the package of the call.
    Publish {
        /// The text of the channel: `<package>.<name>`, then `:` and the key when the channel has one.
        channel: String,
        /// The data of the message.
        data: Value,
    },
    /// `ctx.db.read` (plan user-sql-read, ruling 2): a request of a read with SQL as a user.
    Read(ReadRequest),
}

/// A request of a read as a user: the authority of the view (a user, or full authority, which has no read) and what to do.
struct ReadRequest {
    authority: Authority,
    kind: ReadKind,
}

/// What a request of a read does. Each request but `begin` names its read by its number in the call.
enum ReadKind {
    /// `db.read(fn, { holdMs })`: begins a read.
    Begin { hold: Option<std::time::Duration> },
    /// `read.all`.
    All { read: u64, pieces: Vec<Piece>, values: Vec<SqlValue>, timeout: Option<std::time::Duration> },
    /// `read.explain`.
    Explain { read: u64, pieces: Vec<Piece>, values: Vec<SqlValue> },
    /// The start of `read.stream`.
    Open { read: u64, pieces: Vec<Piece>, values: Vec<SqlValue>, timeout: Option<std::time::Duration> },
    /// The next batch of the stream.
    Next { read: u64, batch: Option<usize> },
    /// The stop of the stream (`return()` of its iterator).
    Close { read: u64 },
    /// The end of the read: `fn` settled.
    End { read: u64 },
}

#[cfg(feature = "test-support")]
impl ReadKind {
    /// The `kind` of the request, for the note of the test server.
    fn name(&self) -> &'static str {
        match self {
            ReadKind::Begin { .. } => "begin",
            ReadKind::All { .. } => "all",
            ReadKind::Explain { .. } => "explain",
            ReadKind::Open { .. } => "open",
            ReadKind::Next { .. } => "next",
            ReadKind::Close { .. } => "close",
            ReadKind::End { .. } => "end",
        }
    }
}

/// A request of `tokens` or `codes`. The text of a token or a code is held as `Zeroizing` memory: it is wiped when the
/// request ends. It has no `Debug`: a request must not print.
enum Secret {
    /// `tokens.sign`.
    Sign { purpose: String, subject: String, data: String, ttl_ms: i64 },
    /// `tokens.verify`.
    Verify { text: Zeroizing<String>, purpose: String },
    /// `codes.issue`; `proof` is the mail of an email-proof code (`proof: 'email'`), which the server sends.
    Issue { purpose: String, subject: String, ttl_ms: i64, digits: usize, proof: Option<CodeMail> },
    /// `codes.redeem`.
    Redeem { id: String, code: Zeroizing<String>, purpose: String },
}

/// A parsed request: the primitive's name, its view, the request, the own key of a write of a job run, and for the
/// commit of a transaction the JSON text of the result of its callback.
struct Parsed {
    name: String,
    view: View,
    request: Request,
    key: Option<WriteKey>,
    result: Option<String>,
    /// The places of the create ops of a write of a job run whose id the server made.
    generated: Vec<usize>,
    /// The user that the text names in `as`.
    named: Option<User>,
    /// The caller of a route that the transaction of this `begin` acts for (`route_rules` sets it).
    bound: Option<User>,
    /// The user that `db.withActor` named: the actor of the audit rows of a write, a raw statement or a transaction of
    /// the request (`Origin::actor`). Only the global `db` and `ctx.admin.db` have it.
    actor: Option<ferrobase_data::UserId>,
}

pub(crate) fn error(code: &'static str, message: impl Into<String>) -> DbError {
    DbError { code, message: message.into(), field: None, reason: None }
}

/// Refuses `db.sql` of a package with no grant `sql` (spec 16.3; ruling 7).
fn refuse_ungranted_sql(request: &Request, name: &str, package: &PackageName, grants: &PackageGrants) -> Result<(), DbError> {
    match request {
        Request::Data(data) => refuse_ungranted(data, name, package, grants),
        _ => Ok(()),
    }
}

/// [`refuse_ungranted_sql`] for a request of data.
fn refuse_ungranted(request: &TxRequest, name: &str, package: &PackageName, grants: &PackageGrants) -> Result<(), DbError> {
    if !matches!(request, TxRequest::Sql { .. }) || grants.allows_sql(package) {
        return Ok(());
    }
    Err(error(
        "capability_missing",
        format!(
            "{name}: the package {package} has no grant sql: an app package asks for it in the capabilities of its manifest; \
             an operator package needs `ferrobase package grant {package}:sql`"
        ),
    ))
}

pub(crate) fn unavailable(name: &str, why: &str) -> DbError {
    error("unavailable_here", format!("{name} does not work here: {why}"))
}

/// A refusal of a request whose form is wrong. The JS half checks the types first (a `TypeError`), so this is a defect
/// of the JS half: `server_error`.
pub(crate) fn invalid(name: &str, why: &str) -> DbError {
    error("server_error", format!("{name}: the request of the primitive is not valid: {why}"))
}

fn text_of<'a>(message: &'a Map<String, Value>, key: &str, name: &str) -> Result<&'a str, DbError> {
    message.get(key).and_then(Value::as_str).ok_or_else(|| invalid(name, &format!("the request has no text {key}")))
}

fn collection_of(message: &Map<String, Value>, name: &str) -> Result<CollectionName, DbError> {
    let text = text_of(message, "collection", name)?;
    CollectionName::parse(text).map_err(|cause| error("unknown_collection", format!("{name}: {cause}")))
}

/// The user of `db.as(user)`, of a check and of a guard: the id and the role that server code gives. Server code that
/// acts as a user is a session of the kind `server` with no second factor (1c ruling R-b): the `session` that a hook
/// sees on its caller is not taken back, so server code cannot act as an impersonation or with a proved factor.
fn user_of(value: Option<&Value>, name: &str) -> Result<Option<User>, DbError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(user)) => {
            let id = user.get("id").and_then(Value::as_str);
            let role = user.get("role").and_then(Value::as_str);
            match (id, role) {
                (Some(id), Some(role)) => Ok(Some(User::server(id.into(), role.into()))),
                _ => Err(invalid(name, "a user has a text id and a text role")),
            }
        }
        Some(_) => Err(invalid(name, "a user is an object")),
    }
}

/// A row from a JSON object. Each value is read as `Value::from_json` reads it; the write path then checks it against
/// its field.
pub(crate) fn row_of(value: Option<&Value>, name: &str) -> Result<Row, DbError> {
    match value {
        Some(Value::Object(fields)) => Ok(fields.iter().map(|(key, value)| (key.clone(), RowValue::from_json(value.clone()))).collect()),
        _ => Err(invalid(name, "a record is an object")),
    }
}

fn op_of(item: &Value, name: &str) -> Result<Op, DbError> {
    let Value::Object(item) = item else {
        return Err(invalid(name, "each op is an object"));
    };
    let collection = |key: &str| -> Result<CollectionName, DbError> {
        let text = item.get(key).and_then(Value::as_str).ok_or_else(|| invalid(name, "the collection of an op is text"))?;
        CollectionName::parse(text).map_err(|cause| error("unknown_collection", format!("{name}: {cause}")))
    };
    let id = || -> Result<RowId, DbError> {
        item.get("id").and_then(Value::as_str).map(RowId::from).ok_or_else(|| invalid(name, "the id of an op is text"))
    };
    if item.contains_key("create") {
        return Ok(Op::Insert { collection: collection("create")?, row: row_of(item.get("record"), name)? });
    }
    if item.contains_key("update") {
        return Ok(Op::Update { collection: collection("update")?, id: id()?, set: row_of(item.get("set"), name)? });
    }
    if item.contains_key("delete") {
        return Ok(Op::Delete { collection: collection("delete")?, id: id()? });
    }
    Err(invalid(name, "an op has create, update or delete"))
}

/// The filter of `db.find`, read as a `sub` reads it: each value is a bound parameter; a null literal is refused.
fn filter_of(value: Option<&Value>, name: &str) -> Result<Option<ferrobase_data::Expr>, DbError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => condition_from_str(&value.to_string()).map(Some).map_err(|cause| {
            let hint = if cause.contains("null") { "; use isNull(x), or not(isNull(x))" } else { "" };
            error("invalid_expression", format!("{name}: the filter is not valid: {cause}{hint}"))
        }),
    }
}

fn order_of(value: Option<&Value>, name: &str) -> Result<Vec<OrderTerm>, DbError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => {
            ferrobase_data::server_code_order(value).map_err(|cause| error("invalid_order", format!("{name}: orderBy: {cause}")))
        }
    }
}

fn limit_of(value: Option<&Value>, name: &str) -> Result<Option<usize>, DbError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|limit| usize::try_from(limit).ok())
            .map(Some)
            .ok_or_else(|| invalid(name, "limit is a whole number of rows")),
    }
}

/// A list of field names (`fields` of `db.get` and `db.find`, and of an expand item); `None` when it is not given. The
/// JS half checks the type first; a list that is not of strings still comes here from a request that skipped the JS
/// half, so it is `invalid_request` (the second layer), never ignored. The data core checks each name against the schema.
fn fields_of(value: Option<&Value>, name: &str) -> Result<Option<Vec<String>>, DbError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or_else(|| invalid_read(name, "fields: each entry is a field name")))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(invalid_read(name, "fields must be a list of field names")),
    }
}

/// One item of `expand`: a path, or an object with exactly the keys `path` and `fields` (ruling R5). Any other form is
/// `invalid_request`, as `fields_of`: an unknown key is refused, never ignored.
fn expand_item(item: &Value, name: &str) -> Result<(String, Option<Vec<String>>), DbError> {
    const WHY: &str = "expand: each item is a path or an object { path, fields }";
    match item {
        Value::String(path) => Ok((path.clone(), None)),
        Value::Object(object) => {
            if object.len() != 2 || !object.contains_key("path") || !object.contains_key("fields") {
                return Err(invalid_read(name, WHY));
            }
            let path = object.get("path").and_then(Value::as_str).ok_or_else(|| invalid_read(name, WHY))?;
            let Some(fields) = fields_of(object.get("fields"), name)? else {
                return Err(invalid_read(name, WHY));
            };
            Ok((path.to_string(), Some(fields)))
        }
        _ => Err(invalid_read(name, WHY)),
    }
}

/// The expand plan of a find, and the field list of each path that has one (`ReadShape::expand_fields`).
type ExpandOption = (Option<ExpandPlan>, Vec<(String, Vec<String>)>);

/// The expand plan of `db.find`, from the paths as a `sub` has them, made against the schema as a `sub` makes it (the
/// plan depends on the schema and the paths only, never on a user or a row), and the field list of each path that has
/// one. The plan and the lists come from the same items, so each path of a list is a node of the plan. A path with a
/// list that is given more than once (also once as a text) is refused (ruling R5).
fn expand_of(value: Option<&Value>, schema: Option<&Schema>, collection: &CollectionName, name: &str) -> Result<ExpandOption, DbError> {
    let items = match value {
        None | Some(Value::Null) => return Ok((None, Vec::new())),
        Some(Value::Array(items)) => items.iter().map(|item| expand_item(item, name)).collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(invalid(name, "expand is a list of paths")),
    };
    let paths: Vec<String> = items.iter().map(|(path, _)| path.clone()).collect();
    let mut lists = Vec::new();
    for (path, fields) in items {
        let Some(fields) = fields else { continue };
        if paths.iter().filter(|other| **other == path).count() > 1 {
            return Err(DbError::from(&QueryError::InvalidReadOption(ReadOptionError::PathTwice { path })));
        }
        lists.push((path, fields));
    }
    let Some(schema) = schema else {
        return Err(unavailable(name, "the database is not attached to the pool"));
    };
    let plan = schema.expand_plan(collection, &paths).map_err(|cause| DbError::from(&QueryError::InvalidExpand(cause)))?;
    Ok((Some(plan), lists))
}

/// `maxBytes` of `db.find`, or `None` when it is not given. The JS half checks that it is a finite number; the data
/// core's range is an integer from 1 to 2^53 - 1 (ruling R10), so a fraction, a negative number, 0 or a larger number
/// is `invalid_request`.
fn max_bytes_of(value: Option<&Value>, name: &str) -> Result<Option<u64>, DbError> {
    let max = ferrobase_data::MAX_INT.unsigned_abs();
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => match number.as_u64() {
            Some(bytes) if (1..=max).contains(&bytes) => Ok(Some(bytes)),
            _ => Err(DbError::from(&QueryError::InvalidReadOption(ReadOptionError::MaxBytesRange { max }))),
        },
        Some(_) => Err(invalid(name, "maxBytes is a number")),
    }
}

/// The group fields and the measures of `db.aggregate`, in the JSON shape of the `agg` frame. The data core checks the
/// counts and each field.
fn aggregate_of(message: &Map<String, Value>, name: &str) -> Result<AggregateQuery, DbError> {
    let refusal = |why: String| error("invalid_aggregate", format!("{name}: {why}"));
    let group_by = match message.get("groupBy") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or_else(|| refusal("a group field is text".to_string())))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(refusal("groupBy is a list of fields".to_string())),
    };
    let measures = match message.get("measures") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => ferrobase_json::from_value::<Vec<Measure>>(value.clone()).map_err(|cause| refusal(format!("measures: {cause}")))?,
    };
    Ok(AggregateQuery { group_by, measures })
}

fn check_of(text: &str, name: &str) -> Result<CheckOperation, DbError> {
    match text {
        "read" => Ok(CheckOperation::Read),
        "create" => Ok(CheckOperation::Create),
        "update" => Ok(CheckOperation::Update),
        "delete" => Ok(CheckOperation::Delete),
        _ => Err(invalid(name, "the operation is read, create, update or delete")),
    }
}

/// A bound value of `db.sql`: the JS half sends an array or an object as its JSON text.
fn sql_value(value: &Value, name: &str) -> Result<SqlValue, DbError> {
    match value {
        Value::Null => Ok(SqlValue::Null),
        Value::Bool(flag) => Ok(SqlValue::Bool(*flag)),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(int), _) => Ok(SqlValue::Int(int)),
            (None, Some(real)) => Ok(SqlValue::Real(real)),
            (None, None) => Err(invalid(name, "a number that SQLite cannot hold")),
        },
        Value::String(text) => Ok(SqlValue::Text(text.clone())),
        Value::Array(_) | Value::Object(_) => Ok(SqlValue::Text(value.to_string())),
    }
}

/// A refusal of a request of a read that server code can make (a bad piece, a bad option): `invalid_request`, as the JS
/// half gives for the same mistake.
fn invalid_read(name: &str, why: &str) -> DbError {
    error("invalid_request", format!("{name}: {why}"))
}

/// The whole number of milliseconds `key` of a read request, or `None` when it is absent.
fn millis_of(message: &Map<String, Value>, key: &str, name: &str) -> Result<Option<std::time::Duration>, DbError> {
    match message.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(|ms| Some(std::time::Duration::from_millis(ms)))
            .ok_or_else(|| invalid_read(name, &format!("{key} is a whole number of milliseconds"))),
    }
}

/// The number of the read that a request names.
fn read_number(message: &Map<String, Value>, name: &str) -> Result<u64, DbError> {
    message.get("read").and_then(Value::as_u64).ok_or_else(|| invalid_read(name, "the request names no read"))
}

/// One piece of a statement as the JS half sends it: a text, `{ p: index }`, `{ t: collection }`,
/// `{ tw: [collection, filter] }`, `{ f: [collection, field] }` or `{ a: alias }`. A piece is data: a text piece goes
/// through the scan, and a name and a filter are checked against the schema when the statement is made.
fn piece_of(at: usize, value: &Value, name: &str) -> Result<Piece, DbError> {
    let bad = || invalid_read(name, &format!("piece {at} is not a piece of read.sql"));
    let collection = |text: &str| CollectionName::parse(text).map_err(|cause| invalid_read(name, &format!("piece {at}: {cause}")));
    let object = match value {
        Value::String(text) => return Ok(Piece::Text(text.clone())),
        Value::Object(object) if object.len() == 1 => object,
        _ => return Err(bad()),
    };
    match object.iter().next() {
        Some((key, Value::Number(index))) if key == "p" => {
            index.as_u64().and_then(|index| usize::try_from(index).ok()).map(Piece::Value).ok_or_else(bad)
        }
        Some((key, Value::String(text))) if key == "t" => collection(text).map(Piece::Table),
        Some((key, Value::Array(pair))) if key == "tw" => match pair.as_slice() {
            [Value::String(owner), filter] => {
                let filter = condition_from_str(&filter.to_string())
                    .map_err(|cause| invalid_read(name, &format!("the filter of read.table is not valid: {cause}")))?;
                Ok(Piece::TableWhere(collection(owner)?, filter))
            }
            _ => Err(bad()),
        },
        Some((key, Value::Array(pair))) if key == "f" => match pair.as_slice() {
            [Value::String(owner), Value::String(field)] => Ok(Piece::Field(collection(owner)?, field.clone())),
            _ => Err(bad()),
        },
        Some((key, Value::String(alias))) if key == "a" => Ok(Piece::Alias(alias.clone())),
        _ => Err(bad()),
    }
}

/// The pieces and the values of a statement of a read request.
fn statement_of(message: &Map<String, Value>, name: &str) -> Result<(Vec<Piece>, Vec<SqlValue>), DbError> {
    let Some(Value::Array(pieces)) = message.get("pieces") else {
        return Err(invalid_read(name, "a statement has a list of pieces"));
    };
    let pieces = pieces.iter().enumerate().map(|(at, piece)| piece_of(at, piece, name)).collect::<Result<Vec<_>, _>>()?;
    let values = match message.get("values") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values.iter().map(|value| sql_value(value, name)).collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(invalid_read(name, "the values of a statement are a list")),
    };
    Ok((pieces, values))
}

/// The kind of a read request and its fields. The ranges of the options are checked by the data core (ruling 30).
fn read_kind_of(message: &Map<String, Value>, name: &str) -> Result<ReadKind, DbError> {
    let kind = message.get("kind").and_then(Value::as_str).unwrap_or_default();
    Ok(match kind {
        "begin" => ReadKind::Begin { hold: millis_of(message, "holdMs", name)? },
        "all" => {
            let (pieces, values) = statement_of(message, name)?;
            ReadKind::All { read: read_number(message, name)?, pieces, values, timeout: millis_of(message, "timeoutMs", name)? }
        }
        "explain" => {
            let (pieces, values) = statement_of(message, name)?;
            ReadKind::Explain { read: read_number(message, name)?, pieces, values }
        }
        "open" => {
            let (pieces, values) = statement_of(message, name)?;
            ReadKind::Open { read: read_number(message, name)?, pieces, values, timeout: millis_of(message, "timeoutMs", name)? }
        }
        "next" => {
            let batch = match message.get("batch") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .and_then(|batch| usize::try_from(batch).ok())
                        .ok_or_else(|| invalid_read(name, "the batch is a whole number of rows"))?,
                ),
            };
            ReadKind::Next { read: read_number(message, name)?, batch }
        }
        "close" => ReadKind::Close { read: read_number(message, name)? },
        "end" => ReadKind::End { read: read_number(message, name)? },
        _ => return Err(invalid_read(name, "a read request is begin, all, explain, open, next, close or end")),
    })
}

/// The memory limit of a runtime as the bound of the reads of its calls (`ReadShape::memory_bytes`); `None` for 0.
/// A pool never gives `None`: `Pool::start` refuses a memory limit of 0.
pub(crate) fn read_memory(memory_bytes: usize) -> Option<NonZeroU64> {
    NonZeroU64::new(u64::try_from(memory_bytes).unwrap_or(u64::MAX))
}

/// Parses one request of the package `package`, which can address what `access` says. `payload` is the bytes beside the
/// request: the payload of an `enqueue` (G115a). `memory_bytes` is the memory limit of the call that sends it: it bounds
/// each `get` and `find` (owner answer O3).
fn parse(
    (text, payload): (&str, Option<&[u8]>),
    schema: Option<&Schema>,
    (package, access): (&PackageName, &Arc<PackageAccess>),
    memory_bytes: Option<NonZeroU64>,
) -> Result<Parsed, DbError> {
    let mut message: Map<String, Value> =
        ferrobase_json::from_str(text).map_err(|cause| invalid("db", &format!("the request is not a JSON object: {cause}")))?;
    let name = message.get("name").and_then(Value::as_str).unwrap_or("db").to_string();
    let view = match message.get("view").and_then(Value::as_str) {
        Some("global") => View::Global,
        Some("ctx") => View::Context,
        Some("tx") => View::Transaction,
        Some("route") => View::Route,
        Some("admin") => View::Admin,
        _ => return Err(invalid(&name, "the request names no view")),
    };
    let named = user_of(message.get("as"), &name)?;
    // `db.withActor(userId)` names the actor of the audit rows: only on the views of full authority (the global `db`
    // and `ctx.admin.db`), never with `as`. It changes no authority; the writer checks the id against `users`.
    let actor = match message.get("actor") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.is_empty() && named.is_none() && matches!(view, View::Global | View::Admin) => {
            Some(ferrobase_data::UserId::from(id.as_str()))
        }
        Some(_) => return Err(invalid(&name, "withActor takes a user id, and only the db of full authority has it")),
    };
    let authority = match &named {
        Some(user) => Authority::User(user.clone()),
        None => Authority::Full,
    };
    let op = text_of(&message, "op", &name)?.to_string();
    let mut generated = Vec::new();
    let request = match op.as_str() {
        "begin" => Request::Begin,
        "commit" => Request::Commit,
        "rollback" => Request::Rollback,
        "get" => Request::Data(TxRequest::Get {
            authority,
            collection: collection_of(&message, &name)?,
            id: RowId::from(text_of(&message, "id", &name)?),
            fields: fields_of(message.get("fields"), &name)?,
            memory_bytes,
        }),
        "find" => {
            let collection = collection_of(&message, &name)?;
            let (expand, expand_fields) = expand_of(message.get("expand"), schema, &collection, &name)?;
            let shape = ReadShape {
                fields: fields_of(message.get("fields"), &name)?,
                expand_fields,
                max_bytes: max_bytes_of(message.get("maxBytes"), &name)?,
                memory_bytes,
            };
            Request::Data(TxRequest::Find {
                authority,
                filter: filter_of(message.get("where"), &name)?,
                order: order_of(message.get("orderBy"), &name)?,
                limit: limit_of(message.get("limit"), &name)?,
                expand,
                collection,
                shape,
            })
        }
        "aggregate" => Request::Data(TxRequest::Aggregate {
            authority,
            collection: collection_of(&message, &name)?,
            filter: filter_of(message.get("where"), &name)?,
            query: aggregate_of(&message, &name)?,
        }),
        "write" => {
            let Some(Value::Array(items)) = message.get("ops") else {
                return Err(invalid(&name, "a write has a list of ops"));
            };
            let ops = items.iter().map(|item| op_of(item, &name)).collect::<Result<Vec<Op>, DbError>>()?;
            generated = items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.get("generated") == Some(&Value::Bool(true)))
                .map(|(place, _)| place)
                .collect();
            // Fail closed (ruling R5): a write with no flag is refused, never served with a default.
            let Some(Value::Bool(records)) = message.get("records") else {
                return Err(invalid(&name, "a write has a boolean records"));
            };
            Request::Data(TxRequest::Write { authority, ops, records: *records })
        }
        "check" => {
            let Some(user) = user_of(message.get("user"), &name)? else {
                return Err(invalid(&name, "a check names its user"));
            };
            let set = match message.get("set") {
                None | Some(Value::Null) => None,
                set => Some(row_of(set, &name)?),
            };
            Request::Data(TxRequest::Check {
                user,
                operation: check_of(text_of(&message, "operation", &name)?, &name)?,
                collection: collection_of(&message, &name)?,
                record: row_of(message.get("record"), &name)?,
                set,
            })
        }
        "sql" => {
            if !matches!(authority, Authority::Full) {
                return Err(unavailable(&name, "raw SQL needs full authority; db.as(user) has no sql"));
            }
            let params = match message.get("params") {
                Some(Value::Array(values)) => values.iter().map(|value| sql_value(value, &name)).collect::<Result<Vec<_>, _>>()?,
                _ => Vec::new(),
            };
            let scope = SqlScope { package: package.clone(), access: access.clone() };
            Request::Data(TxRequest::Sql { text: text_of(&message, "text", &name)?.to_string(), params, scope: Some(scope) })
        }
        // `ctx.db.read` (plan user-sql-read): the pieces and the values are data. Rust checks each name, each peer and each
        // limit again (`ferrobase_data::user_read`).
        "read" => Request::Read(ReadRequest { authority, kind: read_kind_of(&message, &name)? }),
        // `jobs.enqueue`: the JS half checked the name, the payload, the delay and the key (spec 11.2; plan 2, E4).
        "enqueue" => {
            let key = match message.get("key") {
                None | Some(Value::Null) => None,
                Some(Value::String(key)) => Some(key.clone()),
                Some(_) => return Err(invalid(&name, "a key is text")),
            };
            let delay_ms = message.get("delay").and_then(Value::as_i64).ok_or_else(|| invalid(&name, "a delay is a whole number"))?;
            // With no `package`, the job is one of the package of the call.
            let target = match message.get("package") {
                None | Some(Value::Null) => package.clone(),
                Some(Value::String(target)) => PackageName::parse(target)
                    .map_err(|cause| error("invalid_request", format!("{name}: the package is not a name: {cause}")))?,
                Some(_) => return Err(invalid(&name, "a package is text")),
            };
            // The key of an enqueue for another package is one of its sender: the sender cannot take a key that the
            // owner uses, and so hold back a job of the owner. No package name has a NUL, so two senders never share one,
            // and no key has a NUL, so no own key has the form of a cross key.
            if key.as_ref().is_some_and(|key| key.contains('\0')) {
                return Err(error("invalid_request", format!("{name}: the key must have no NUL")));
            }
            let key = key.map(|key| if target == *package { key } else { format!("{}\0{key}", package.as_str()) });
            if message.contains_key("payload") {
                return Err(invalid(&name, "the payload goes beside the request, not in it"));
            }
            let payload = payload
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .ok_or_else(|| invalid(&name, "the payload of a job is UTF-8 text beside the request"))?;
            Request::Data(TxRequest::Enqueue(NewJob {
                package: target.as_str().to_string(),
                name: text_of(&message, "job", &name)?.to_string(),
                payload: payload.to_string(),
                key,
                delay_ms,
            }))
        }
        // `kv.get`, `kv.set`, `kv.delete`, `kv.list` and `kv.limit` (ruling 20): the JS half checked the limits, and the data core checks
        // them again. The request names no package: a field `package` is ignored, and the package is the one of the call.
        "kv" => Request::Data(TxRequest::Kv(kv_of(&message, package, &name)?)),
        // `tokens.sign`, `tokens.verify`, `codes.issue` and `codes.redeem` (ruling 23): the JS half checked the limits, and
        // `tokens.rs` checks them again. The request names no package: it is the package of the call.
        "token.sign" | "token.verify" | "code.issue" | "code.redeem" => Request::Secret(secret_of(&op, &mut message, &name)?),
        // `secrets.get`: the JS half checked the key; the request names no package, it is the package of the call.
        "secret.get" => {
            let key = text_of(&message, "key", &name)?;
            if key.is_empty() || key.len() > MAX_SECRET_KEY_BYTES {
                return Err(invalid(&name, "a secret key is 1 to 48 bytes"));
            }
            Request::PackageSecret { key: key.to_string() }
        }
        // `ctx.put` (plan 4d, ruling 26): the JS half sends the collection and the id only.
        "seed.owned" | "seed.mark" => Request::Seed {
            mark: op == "seed.mark",
            collection: collection_of(&message, &name)?,
            id: RowId::from(text_of(&message, "id", &name)?),
        },
        // The end of the callback of a build hook: no field but the view.
        "build.done" => Request::BuildDone,
        // `channels.publish`: the JS half sends the data as JSON text; Rust checks the channel, the key and the size
        // again (`serve_publish`).
        "publish" => Request::Publish {
            channel: text_of(&message, "channel", &name)?.to_string(),
            data: ferrobase_json::from_str(text_of(&message, "data", &name)?)
                .map_err(|cause| invalid(&name, &format!("the data is not JSON: {cause}")))?,
        },
        // `db.auditLog(query)`: on the global `db` (and `db.as(user)`), `ctx.db` of a route and `ctx.admin.db`; never on a
        // transaction, a hook or a guard. Rust reads each field of the query again (`audit_log::query_of`).
        "auditLog" => {
            if !matches!(view, View::Global | View::Admin | View::Route) {
                return Err(unavailable(&name, "the audit log is read on db, db.as(user), ctx.db and ctx.admin.db, not in a transaction"));
            }
            Request::AuditLog { authority, query: crate::audit_log::query_of(message.get("query"), &name)? }
        }
        // `db.audit.event(event)`: on the global `db`, `ctx.admin.db` (each also with `withActor`) and the handle of a
        // transaction; never with `as`. The package is the package of the request, never a text of it; Rust checks each
        // value again (`AuditEvent::new`), and the writer checks the collection against its schema.
        "auditEvent" => {
            if !matches!(view, View::Global | View::Admin | View::Transaction) || named.is_some() {
                return Err(unavailable(
                    &name,
                    "an event is written by db, ctx.admin.db, db.withActor(userId) and the handle of a transaction",
                ));
            }
            Request::Data(TxRequest::AuditEvent(event_of(&message, package, &name)?))
        }
        _ => return Err(invalid(&name, "the request names no known operation")),
    };
    let addressed = match &request {
        Request::Data(
            TxRequest::Get { collection, .. }
            | TxRequest::Find { collection, .. }
            | TxRequest::Aggregate { collection, .. }
            | TxRequest::Check { collection, .. },
        )
        | Request::Seed { collection, .. } => vec![collection],
        Request::Data(TxRequest::Write { ops, .. }) => ops
            .iter()
            .map(|op| match op {
                Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. } => collection,
            })
            .collect(),
        _ => Vec::new(),
    };
    // A package reaches the collections of itself, of its peers and of core: the same rule as a hook of the table. A
    // collection of a package that is not installed does not exist: `unknown_collection` says that, below.
    let installed = |collection: &&CollectionName| collection.package().is_some_and(|owner| access.is_installed(owner.as_str()));
    if let Some(refused) =
        addressed.into_iter().find(|collection| installed(collection) && !access.can_address(package, collection.package()))
    {
        return Err(error(
            "collection_not_a_peer",
            format!("{name}: the package {} cannot name the collection {refused}: its package is not a peer", package.as_str()),
        ));
    }
    // The own key of a write of a job run (plan 2, Task 2B): the JS half checked it. Only a record write and the begin
    // of a transaction have one.
    let key = match (message.get("key"), &request) {
        // The `key` of `secret.get` is the short key of the secret, not the key of a write.
        (None | Some(Value::Null), _) | (_, Request::Data(TxRequest::Enqueue(_) | TxRequest::Kv(_)) | Request::PackageSecret { .. }) => {
            None
        }
        (Some(Value::String(key)), Request::Begin | Request::Data(TxRequest::Write { .. })) => {
            Some(WriteKey::parse(key).map_err(|cause| invalid(&name, &format!("the key is not a write key: {cause}")))?)
        }
        (Some(_), _) => return Err(invalid(&name, "only a write and a transaction have a key, and a key is text")),
    };
    // The result of the callback of `db.transaction`, which the key of a job run stores as its answer (spec 11.4).
    let result = match (message.get("result"), &request) {
        (None | Some(Value::Null), _) => None,
        (Some(Value::String(result)), Request::Commit) => Some(result.clone()),
        (Some(_), _) => return Err(invalid(&name, "only a commit has a result, and a result is JSON text")),
    };
    Ok(Parsed { name, view, request, key, result, generated, named, bound: None, actor })
}

/// The authority of a request that reads or writes records.
fn authority_of(request: &mut Request) -> Option<&mut Authority> {
    match request {
        Request::Data(
            TxRequest::Get { authority, .. }
            | TxRequest::Find { authority, .. }
            | TxRequest::Aggregate { authority, .. }
            | TxRequest::Write { authority, .. },
        )
        | Request::Read(ReadRequest { authority, .. })
        | Request::AuditLog { authority, .. } => Some(authority),
        _ => None,
    }
}

/// A `can` or `authorize` of the caller's own id checks the caller with its session values (kind, second factor), as
/// `ctx.db` does: the text of `{ id, role }` only names the caller, it never gives the session of server code.
fn caller_check(request: &mut Request, caller: &User) {
    if let Request::Data(TxRequest::Check { user, .. }) = request
        && user.id == caller.id
    {
        *user = caller.clone();
    }
}

/// The caller of a route call as it is now, for a request that writes (a record, a raw statement, an enqueue, a KV write,
/// a one-time code), begins or commits: the identity that [`RouteIdentity::recheck`] reads again. A caller that is gone
/// (its session ended, its user disabled, its actor demoted, its token ended) gets `session_ended`. `None` for a request
/// that needs no check, and for a call with no caller.
async fn fresh_caller(outside: &Outside, parsed: &Parsed) -> Result<Option<RouteIdentity>, DbError> {
    // Each request that may change data: a record write, a begin, a commit, a raw statement (it may write), an enqueue, an
    // event of the audit log, a KV write, and the issue or the use of a one-time code (each writes the table of the
    // codes). A caller that is gone makes none of them, in any view that acts in the call of that caller. `tokens.sign` and `tokens.verify` write
    // nothing.
    // A read of the audit log reads the caller again too, as `ctx.auth.events` does: a caller whose session ended reads
    // nothing.
    let needs = matches!(
        parsed.request,
        Request::Begin
            | Request::Commit
            | Request::AuditLog { .. }
            | Request::Secret(Secret::Issue { .. } | Secret::Redeem { .. })
            | Request::Data(
                TxRequest::Write { .. }
                    | TxRequest::Sql { .. }
                    | TxRequest::Enqueue(_)
                    | TxRequest::AuditEvent(_)
                    | TxRequest::Kv(KvOp::Set { .. } | KvOp::Delete { .. } | KvOp::Limit { .. })
            )
    );
    if !needs || parsed.view == View::Global {
        return Ok(None);
    }
    recheck_caller(outside, &parsed.name).await
}

/// The caller of a route call as it is now; `None` for a call with no caller to read again. A caller that is gone gets
/// `session_ended`.
pub(crate) async fn recheck_caller(outside: &Outside, name: &str) -> Result<Option<RouteIdentity>, DbError> {
    let recheck = outside.route.as_ref().and_then(|route| route.caller.as_ref()).and_then(|caller| caller.recheck.clone());
    let Some(recheck) = recheck else { return Ok(None) };
    let name = name.to_string();
    // A function call marks its record: the hub closes the socket of a caller that is gone also when the function catches
    // the refusal and answers with a value.
    let record = outside.seq.clone();
    blocking(move || {
        recheck.0.check().map_err(|gone| match gone {
            CallerGone::Ended => {
                if let Some(record) = &record {
                    record.mark_caller_gone();
                }
                error("session_ended", format!("{name}: the session of this request has ended"))
            }
            CallerGone::Fault => error("server_busy", format!("{name}: the session of this request could not be read; send it again")),
        })
    })
    .await
    .map(Some)
}

/// The rules of the views of a route call (ruling 6 as pre-flight B1 changed it; S1, S16, B2). Server code is trusted
/// (spec 15.1), so these checks stop a mistake, not an attack: the host decides from the call, not from the text.
///
/// - `global` is refused in a route; `route` and `admin` are refused outside one.
/// - `route` acts for the caller: the text must name the caller's id, and Rust uses the user of the identity (never the
///   role of the text). A route with no caller has no `route` view. A caller whose token cannot write has no write and
///   no `begin`; a caller whose token cannot read has no other request (fix H ruling R9: each of them answers data).
/// - A transaction that `route` began is bound to the caller: its `tx` requests must name the caller too, and each
///   request that is not a write, a commit or a rollback needs `read` (the scopes of `fresh`, else of the caller).
/// - `ctx` and `tx` keep their 3a meaning for the requests that carry no authority (`enqueue`, `check`, `kv`); a `ctx`
///   request that reads or writes records has no use in a route and is refused.
///
/// `fresh` is the caller as it is now, read for a write, a begin or a commit (`fresh_caller`); it takes the place of the
/// caller that the call started with, so a role or a scope that changed meanwhile is the one that the write uses. `can`
/// and `authorize` of the caller's id check the identity of the caller, with its session values, as `ctx.db` does.
fn route_rules(scope: &CallScope, outside: &Outside, parsed: &mut Parsed, fresh: Option<&RouteIdentity>) -> Result<(), DbError> {
    let name = parsed.name.clone();
    let Some(route) = &outside.route else {
        if matches!(parsed.view, View::Route | View::Admin) {
            return Err(unavailable(&name, "the views route and admin work only in a route call"));
        }
        return Ok(());
    };
    match parsed.view {
        View::Global => Err(unavailable(
            &name,
            "the global db has no place in a route: use ctx.db, which acts for the caller, or ctx.admin.db, which has full authority",
        )),
        View::Admin if route.admin => {
            // `ctx.admin.db.as(ctx.user)` names the caller: its read of the audit log has the checks of the caller on
            // `ctx.db` (an API token or a session of the kind `server` is refused), as `can` and `authorize` check the
            // caller's own id with its session.
            let caller = fresh.or(route.caller.as_ref());
            if matches!(parsed.request, Request::AuditLog { .. })
                && let Some(identity) = caller.filter(|identity| parsed.named.as_ref().map(|user| &user.id) == Some(&identity.user.id))
            {
                crate::audit_log::caller_check(identity, &name)?;
            }
            Ok(())
        }
        // A function rule of a channel acts only for its user (ruling 12 of plan 2d-2), also with an admin view that the
        // module kept from another call.
        View::Admin => Err(unavailable(&name, "a rule of a channel acts for its user: it has no ctx.admin.db")),
        View::Route => {
            let Some(identity) = fresh.or(route.caller.as_ref()) else {
                return Err(unavailable(
                    &name,
                    "a public route with no caller has no ctx.db; check the token or the code, then use ctx.admin.db",
                ));
            };
            if parsed.named.as_ref().map(|user| &user.id) != Some(&identity.user.id) {
                return Err(unavailable(&name, "ctx.db acts for the caller of the route, and for no other user"));
            }
            if matches!(parsed.request, Request::AuditLog { .. }) {
                crate::audit_log::caller_check(identity, &name)?;
            }
            let writes = matches!(parsed.request, Request::Begin | Request::Data(TxRequest::Write { .. }));
            let needed = if writes { ScopeNeed::Write } else { ScopeNeed::Read };
            if let Some(scope) = RouteScopes::lacking(identity.scopes, needed) {
                return Err(error("insufficient_scope", format!("{name}: the token of this request has no scope {scope}")));
            }
            if matches!(parsed.request, Request::Begin) {
                parsed.bound = Some(identity.user.clone());
            }
            if let Some(authority) = authority_of(&mut parsed.request) {
                *authority = Authority::User(identity.user.clone());
            }
            caller_check(&mut parsed.request, &identity.user);
            Ok(())
        }
        View::Transaction => {
            let CallScope::InTransaction { bound: Some(caller), .. } = scope else { return Ok(()) };
            let caller = fresh.map_or(caller, |fresh| &fresh.user);
            let ends = matches!(parsed.request, Request::Commit | Request::Rollback | Request::Data(TxRequest::Write { .. }));
            let scopes = fresh.or(route.caller.as_ref()).and_then(|identity| identity.scopes);
            if !ends && let Some(scope) = RouteScopes::lacking(scopes, ScopeNeed::Read) {
                return Err(error("insufficient_scope", format!("{name}: the token of this request has no scope {scope}")));
            }
            if matches!(parsed.request, Request::Data(TxRequest::Sql { .. })) {
                return Err(unavailable(&name, "a transaction of ctx.db has no sql: it acts for the caller"));
            }
            if matches!(parsed.request, Request::Data(TxRequest::AuditEvent(_))) {
                return Err(unavailable(&name, "a transaction of ctx.db acts for the caller: write an event with ctx.admin.db"));
            }
            let named = parsed.named.as_ref().map(|user| &user.id);
            if let Some(authority) = authority_of(&mut parsed.request) {
                if named != Some(&caller.id) {
                    return Err(unavailable(&name, "this transaction acts for the caller of the route, and for no other user"));
                }
                *authority = Authority::User(caller.clone());
            }
            caller_check(&mut parsed.request, caller);
            Ok(())
        }
        View::Context => {
            if authority_of(&mut parsed.request).is_some() || matches!(parsed.request, Request::Data(TxRequest::Sql { .. })) {
                return Err(unavailable(
                    &name,
                    "in a route use ctx.db, which acts for the caller, or ctx.admin.db, which has full authority",
                ));
            }
            if let Some(identity) = &route.caller {
                caller_check(&mut parsed.request, &identity.user);
            }
            Ok(())
        }
    }
}

/// The event of a request `{ op: 'auditEvent', event: { kind, collection, record, detail } }` of the package `package`.
/// A field other than these four, and a value of the wrong type, are refused with `audit_event`, as each bad value is;
/// `AuditEvent::new` checks the values.
fn event_of(message: &Map<String, Value>, package: &PackageName, name: &str) -> Result<ferrobase_data::AuditEvent, DbError> {
    let refuse = |why: String| error(ferrobase_data::AUDIT_EVENT, format!("{name}: {why}"));
    let Some(Value::Object(event)) = message.get("event") else {
        return Err(refuse("the event is an object: { kind, collection, record, detail }".to_string()));
    };
    if let Some(other) = event.keys().find(|key| !matches!(key.as_str(), "kind" | "collection" | "record" | "detail")) {
        return Err(refuse(format!("an event has no field {other:?}")));
    }
    let text = |key: &str| match event.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(refuse(format!("the {key} of an event is text"))),
    };
    let kind = text("kind")?.unwrap_or_default();
    let (collection, record) = (text("collection")?, text("record")?);
    let detail = event.get("detail").cloned().unwrap_or(Value::Null);
    ferrobase_data::AuditEvent::new(package, kind, collection, record, detail)
        .map_err(|refusal| DbError { message: format!("{name}: {refusal}"), ..DbError::from(&refusal) })
}

fn optional_text(message: &Map<String, Value>, key: &str, name: &str) -> Result<Option<String>, DbError> {
    match message.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(name, &format!("{key} is text"))),
    }
}

/// The KV operation of a request `{ op: 'kv', kind, key, value, ttl, ifAbsent, prefix, after, limit, max, windowMs }`.
fn kv_of(message: &Map<String, Value>, package: &PackageName, name: &str) -> Result<KvOp, DbError> {
    let package = package.as_str().to_string();
    let key = || -> Result<String, DbError> { Ok(text_of(message, "key", name)?.to_string()) };
    match text_of(message, "kind", name)? {
        "get" => Ok(KvOp::Get { package, key: key()? }),
        "delete" => Ok(KvOp::Delete { package, key: key()? }),
        "set" => {
            let ttl_ms = match message.get("ttl") {
                None | Some(Value::Null) => None,
                Some(ttl) => Some(ttl.as_i64().ok_or_else(|| invalid(name, "a ttl is a whole number"))?),
            };
            let if_absent = message.get("ifAbsent").and_then(Value::as_bool).ok_or_else(|| invalid(name, "ifAbsent is true or false"))?;
            Ok(KvOp::Set { package, key: key()?, value: text_of(message, "value", name)?.to_string(), ttl_ms, if_absent })
        }
        "list" => {
            let limit = message.get("limit").and_then(Value::as_u64).and_then(|limit| usize::try_from(limit).ok());
            Ok(KvOp::List {
                package,
                prefix: optional_text(message, "prefix", name)?.unwrap_or_default(),
                after: optional_text(message, "after", name)?,
                limit: limit.ok_or_else(|| invalid(name, "a limit is a whole number"))?,
            })
        }
        "limit" => {
            let whole = |field: &str| {
                message.get(field).and_then(Value::as_i64).ok_or_else(|| invalid(name, &format!("{field} is a whole number")))
            };
            Ok(KvOp::Limit { package, key: key()?, max: whole("max")?, window_ms: whole("windowMs")?, cost: whole("cost")? })
        }
        _ => Err(invalid(name, "the request names no known kind of KV operation")),
    }
}

/// The text `key` of the request, taken out of it so that no second copy stays in the parsed map.
fn take_text(message: &mut Map<String, Value>, key: &str, name: &str) -> Result<Zeroizing<String>, DbError> {
    match message.remove(key) {
        Some(Value::String(text)) => Ok(Zeroizing::new(text)),
        _ => Err(invalid(name, &format!("the request has no text {key}"))),
    }
}

/// A refusal of an option of an email-proof code that the JS half checks too: `invalid_request` (the request came past
/// the JS half).
fn invalid_proof(name: &str, why: &str) -> DbError {
    error("invalid_request", format!("{name}: {why}"))
}

/// The mail of an email-proof code of the request `{ …, proof: 'email', mail: { subject, text } }`; `None` when
/// the request has no `proof` (or `proof` is null) and no `mail`. Each other form is `invalid_request`.
fn proof_mail_of(message: &Map<String, Value>, name: &str) -> Result<Option<CodeMail>, DbError> {
    let proof = message.get("proof").filter(|value| !value.is_null());
    let mail = message.get("mail").filter(|value| !value.is_null());
    match (proof, mail) {
        (None, None) => Ok(None),
        (Some(Value::String(kind)), Some(Value::Object(mail))) if kind == "email" => {
            let text = |key: &str| match mail.get(key) {
                Some(Value::String(text)) => Ok(text.clone()),
                _ => Err(invalid_proof(name, &format!("mail.{key} must be a text"))),
            };
            // An HTML part could put the code in a URL that a remote image load or a link scanner opens.
            if mail.contains_key("html") {
                return Err(invalid_proof(name, "an email-proof mail is plain text: it has no html"));
            }
            if let Some(key) = mail.keys().find(|key| !matches!(key.as_str(), "subject" | "text")) {
                let cut: String = key.chars().take(64).collect();
                return Err(invalid_proof(name, &format!("{cut} is not a field of mail")));
            }
            Ok(Some(CodeMail { subject: text("subject")?, text: text("text")? }))
        }
        (Some(Value::String(kind)), _) if kind == "email" => Err(invalid_proof(name, "a code with proof 'email' needs mail")),
        (Some(_), _) => Err(invalid_proof(name, "proof must be 'email'")),
        (None, Some(_)) => Err(invalid_proof(name, "mail needs proof 'email'")),
    }
}

/// The request of `tokens.sign`, `tokens.verify`, `codes.issue` or `codes.redeem`:
/// `{ op, name, view, as, purpose, … }` with `subject`, `data` (JSON text) and `ttl` for a sign, `text` for a verify,
/// `subject`, `ttl` and `digits` for an issue, and `id` and `code` for a redeem.
fn secret_of(op: &str, message: &mut Map<String, Value>, name: &str) -> Result<Secret, DbError> {
    let purpose = text_of(message, "purpose", name)?.to_string();
    let ttl_ms = || message.get("ttl").and_then(Value::as_i64).ok_or_else(|| invalid(name, "a ttl is a whole number"));
    match op {
        "token.sign" => Ok(Secret::Sign {
            subject: text_of(message, "subject", name)?.to_string(),
            data: text_of(message, "data", name)?.to_string(),
            ttl_ms: ttl_ms()?,
            purpose,
        }),
        "code.issue" => {
            let digits = message.get("digits").and_then(Value::as_u64).and_then(|digits| usize::try_from(digits).ok());
            Ok(Secret::Issue {
                subject: text_of(message, "subject", name)?.to_string(),
                ttl_ms: ttl_ms()?,
                digits: digits.ok_or_else(|| invalid(name, "digits is a whole number"))?,
                proof: proof_mail_of(message, name)?,
                purpose,
            })
        }
        "token.verify" => Ok(Secret::Verify { text: take_text(message, "text", name)?, purpose }),
        _ => Ok(Secret::Redeem { id: text_of(message, "id", name)?.to_string(), code: take_text(message, "code", name)?, purpose }),
    }
}

/// The message of the refusal of a request of `tokens` or `codes` for a pool with no key.
const NO_KEY: &str = "no key is attached";

/// The message of the refusal of a code outside its place: a code is not part of a record write, so an orphan code (one
/// that a rolled-back write left) cannot come to be.
const CODES_NOT_HERE: &str = "a code is not part of a record write: use codes outside a transaction, a hook and a guard";

/// The message of a read as a user in a guard, a hook or a data step.
const NO_READ_IN_A_LEASE: &str =
    "a guard, a before hook, a beforeCommit hook and a data step have no db.read: they read on the connection of their write";

/// The message of a read as a user with full authority.
const NO_READ_WITH_FULL_AUTHORITY: &str =
    "a read with SQL acts for a user: use ctx.db.read, or db.as(user).read; full authority has db.sql";

/// The message of a read as a user while the call holds a transaction.
const NO_READ_IN_A_TRANSACTION: &str = "db.read is not available while a transaction is open: a transaction reads on the writer";

/// The default hold of a read (`holdMs`).
const DEFAULT_READ_HOLD: std::time::Duration = std::time::Duration::from_secs(120);

/// The default batch of a stream (`batch`).
const DEFAULT_STREAM_BATCH: usize = 500;

/// The message of each refused request of a seat rule: the rule decides from its context only.
pub(crate) const SEAT_IS_PURE: &str = "a seat rule decides from its context only: it has no db, no KV, no jobs and no network";

/// `tokens.sign` or `tokens.verify`: the key and the clock of the database, and no table.
fn token_value(pool: &Pool, package: &PackageName, name: &str, secret: &Secret) -> Result<Value, DbError> {
    let key = pool.token_key().ok_or_else(|| unavailable(name, NO_KEY))?;
    let database = pool.database().ok_or_else(|| unavailable(name, "the database is not attached to the pool"))?;
    let now_ms = database.clock().now_ms();
    match secret {
        // Plan 2d-3 ruling 53: the `yjs.` purposes are the server's (a share token of spec 14.5 is minted only by the
        // server path, which checks the caller's rights); the JS of a package cannot mint one by hand.
        Secret::Sign { purpose, .. } if purpose.starts_with(tokens::SERVER_PURPOSE_PREFIX) => Err(DbError {
            code: "not_allowed",
            message: format!("{name}: a purpose that starts with `{}` is the server's", tokens::SERVER_PURPOSE_PREFIX),
            field: None,
            reason: None,
        }),
        Secret::Sign { purpose, subject, data, ttl_ms } => {
            let request = SignRequest { purpose, subject, data, ttl_ms: *ttl_ms };
            tokens::sign(key.as_ref(), package.as_str(), &request, now_ms).map(|token| json!({ "token": token }))
        }
        Secret::Verify { text, purpose } => tokens::verify(key.as_ref(), package.as_str(), text, purpose, now_ms)
            .map(|verified| json!({ "subject": verified.subject, "data": verified.data, "expiresAt": verified.expires_at })),
        Secret::Issue { .. } | Secret::Redeem { .. } => Err(invalid(name, "this is not a request of a token")),
    }
}

/// What an email-proof issue needs after its checks: the service, the normal form of the email, and the mail.
struct ProofIssue {
    sessions: Arc<dyn AppSessions>,
    email: String,
    mail: CodeMail,
}

/// The checks of an email-proof code before it is made, in order: the ttl and the mail again (`invalid_request`; the JS
/// half checks them first), a sessions service and a route call (`unavailable_here`), then the service's checks (the
/// normal form of `subject`, class K).
fn proof_issue(outside: &Outside, name: &str, ttl_ms: i64, subject: &str, mail: CodeMail) -> Result<ProofIssue, DbError> {
    if ttl_ms > MAX_PROOF_CODE_TTL_MS {
        return Err(invalid_proof(name, "the ttl of an email-proof code is at most 15 minutes"));
    }
    if let Some(problem) = mail_problem(&mail) {
        return Err(invalid_proof(name, problem));
    }
    let sessions = outside.pool.sessions().ok_or_else(|| unavailable(name, "an email-proof code needs a server"))?;
    let http = outside
        .route
        .as_ref()
        .and_then(|route| route.http.as_ref())
        .ok_or_else(|| unavailable(name, "an email-proof code works only in a route call"))?;
    let email = sessions.code_check(&outside.package, http.client().ip, subject).map_err(|refusal| error(refusal.code, refusal.message))?;
    Ok(ProofIssue { sessions, email, mail })
}

/// `codes.issue` or `codes.redeem`, outside a transaction: the keyed hash goes to the writer in its own small write
/// transaction, with the claim of the request (a code of a call that ended before the writer reached it is not stored, and
/// a redeem of such a call does not use the code).
async fn code_value(outside: &Outside, name: &str, secret: Secret) -> Result<Value, DbError> {
    let key = outside.pool.token_key().ok_or_else(|| unavailable(name, NO_KEY))?;
    let database = outside.database.clone();
    let now_ms = database.clock().now_ms();
    #[cfg(feature = "test-support")]
    let pool = outside.pool.clone();
    match secret {
        Secret::Issue { purpose, subject, ttl_ms, digits, proof } => {
            let limits_ok = tokens::purpose_ok(&purpose)
                && tokens::subject_ok(&subject)
                && (tokens::MIN_TTL_MS..=tokens::MAX_CODE_TTL_MS).contains(&ttl_ms)
                && (tokens::MIN_DIGITS..=tokens::MAX_DIGITS).contains(&digits);
            if !limits_ok {
                return Err(invalid(name, "a purpose, a subject, a ttl or the digits are out of their limit"));
            }
            // An email-proof code: the checks and the class K count come before the code is made, so a refused issue makes
            // no row and sends no mail.
            let proof = match proof {
                None => None,
                Some(mail) => Some(proof_issue(outside, name, ttl_ms, &subject, mail)?),
            };
            let subject = proof.as_ref().map_or(subject, |proof| proof.email.clone());
            let no_bytes = |cause: &dyn std::fmt::Display| error("server_error", format!("{name}: no random bytes: {cause}"));
            // The digits and the id come from the operating system also in a seeded pool, by design: the streams of a seed
            // are public, and a code protects an account.
            let code = outside.pool.new_code(digits).map_err(|cause| no_bytes(&cause))?;
            let mut random = [0_u8; 10];
            getrandom::fill(&mut random).map_err(|cause| no_bytes(&cause))?;
            let id = ferrobase_data::new_ulid(u64::try_from(now_ms).unwrap_or(0), random);
            let package = outside.package.as_str().to_string();
            let mac = tokens::code_hash(key.as_ref(), &package, &id, &code)?;
            let expires_at = now_ms.checked_add(ttl_ms).ok_or_else(|| invalid(name, "the clock is at its end"))?;
            let stored_id = id.clone();
            let claim = AbandonOnDrop(outside.claim.clone());
            let held = claim.0.clone();
            let kind = proof.as_ref().map(|_| "email");
            let stored = blocking(move || {
                #[cfg(feature = "test-support")]
                pool.note_for_tests("outside:code.issue");
                database.code_issue(&package, &stored_id, &purpose, &subject, *mac, expires_at, kind, Some(held))
            })
            .await;
            drop(claim);
            stored?;
            let Some(ProofIssue { sessions, email, mail }) = proof else {
                return Ok(json!({ "id": id, "code": code.as_str() }));
            };
            // The code goes only into the mail: the answer has the id alone. A mail that fails keeps the row, which
            // expires; the caller gets the error of the mail.
            let request = MailCodeRequest { package: outside.package.clone(), email, code, mail };
            sessions.send_code(request).await.map_err(|refusal| error(refusal.code, refusal.message))?;
            Ok(json!({ "id": id }))
        }
        Secret::Redeem { id, code, purpose } => {
            // In a route call, class T of the client address comes first (decision D9): an address that failed too many
            // email-proof redeems redeems no code now.
            let http = outside.route.as_ref().and_then(|route| route.http.as_ref());
            let guarded = http.and_then(|http| outside.pool.sessions().map(|sessions| (sessions, http.client().ip)));
            if let Some((sessions, ip)) = &guarded {
                sessions.proof_check(*ip).map_err(|refusal| error(refusal.code, refusal.message))?;
            }
            // A text that is not a code of the right shape cannot match a row: no read, no try.
            if !ferrobase_data::is_ulid(&id) || !tokens::code_shape_ok(&code) || !tokens::purpose_ok(&purpose) {
                return Err(tokens::invalid_code());
            }
            let package = outside.package.as_str().to_string();
            let mac = tokens::code_hash(key.as_ref(), &package, &id, &code)?;
            let claim = AbandonOnDrop(outside.claim.clone());
            let held = claim.0.clone();
            let answer = blocking(move || {
                #[cfg(feature = "test-support")]
                pool.note_for_tests("outside:code.redeem");
                database.code_redeem(&package, &id, &purpose, *mac, Some(held))
            })
            .await;
            drop(claim);
            match answer? {
                ferrobase_data::Redeemed::Subject { subject, proof } => {
                    // The stored subject of an email-proof code is the normal form of the email already. Only a route
                    // call keeps the proof, in the slot of this attempt (R7).
                    if proof && let Some(route) = outside.route.as_ref().filter(|route| route.http.is_some()) {
                        route.proof.set(EmailProof { package: outside.package.clone(), email: subject.clone() });
                    }
                    Ok(json!({ "subject": subject }))
                }
                ferrobase_data::Redeemed::Invalid { proof } => {
                    if proof && let Some((sessions, ip)) = &guarded {
                        sessions.failed_proof(*ip);
                    }
                    Err(tokens::invalid_code())
                }
            }
        }
        Secret::Sign { .. } | Secret::Verify { .. } => Err(invalid(name, "this is not a request of a code")),
    }
}

/// The answer text to a request of `tokens` or `codes` of a call outside a hook.
async fn serve_secret(outside: &Outside, name: &str, view: View, in_transaction: bool, secret: Secret) -> String {
    let answer = if view == View::Transaction && !in_transaction {
        Err(error("transaction_closed", format!("{name}: the transaction has ended")))
    } else if matches!(secret, Secret::Sign { .. } | Secret::Verify { .. }) {
        token_value(&outside.pool, &outside.package, name, &secret)
    } else if in_transaction {
        Err(unavailable(name, CODES_NOT_HERE))
    } else {
        code_value(outside, name, secret).await
    };
    answer.map_or_else(|refusal| error_text(&refusal), |value| value.to_string())
}

/// The longest short key of a secret, in bytes (the same limit as a key of a setting).
const MAX_SECRET_KEY_BYTES: usize = 48;

/// `{"value": <text or null>}`, written into one `Zeroizing` buffer. `json!` and `to_string` would make two copies that
/// nothing wipes. The buffer has room for the worst escape (6 bytes for 1), so it never moves to a new allocation.
fn secret_answer(value: Option<&str>) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(value.map_or(0, |text| text.len() * 6) + 16));
    out.push_str("{\"value\":");
    match value {
        None => out.push_str("null"),
        Some(text) => {
            out.push('"');
            for ch in text.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\u{8}' => out.push_str("\\b"),
                    '\u{c}' => out.push_str("\\f"),
                    control if control < ' ' => {
                        out.push_str("\\u00");
                        for nibble in [u32::from(control) >> 4, u32::from(control) & 0xf] {
                            out.push(char::from_digit(nibble, 16).unwrap_or('0'));
                        }
                    }
                    other => out.push(other),
                }
            }
            out.push('"');
        }
    }
    out.push('}');
    out
}

/// The answer text to `secrets.get`: `{"value": <text or null>}`. The text of the value is in no log line and in no error:
/// a refusal has the code of the failure and no more.
async fn serve_package_secret(outside: &Outside, name: &str, key: &str) -> String {
    let Some(secrets) = outside.pool.package_secrets() else {
        return error_text(&error("secret_unavailable", format!("{name}: the secrets of the packages are not attached")));
    };
    let (package, text_key) = (outside.package.clone(), key.to_string());
    // The store of secrets reads the database, so the read leaves the thread of the call.
    let read = blocking(move || Ok(secrets.get(&package, &text_key))).await;
    let answer = match read {
        // The buffer holds the one copy of the answer, and it is wiped on a drop. `std::mem::take` moves it out with no copy.
        Ok(Ok(value)) => return std::mem::take(&mut *secret_answer(value.as_deref().map(String::as_str))),
        Ok(Err(PackageSecretError::Unknown { .. })) => {
            error("secret_unknown_key", format!("{name}: the package {} declares no secret {key}", outside.package.as_str()))
        }
        // The text of the failure is dropped: it comes from the store of secrets, and a value must not travel in it.
        Ok(Err(PackageSecretError::Unavailable(_))) => error("secret_unavailable", format!("{name}: the secret could not be read")),
        Err(failure) => failure,
    };
    error_text(&answer)
}

/// The answer to a request of `tokens` or `codes` that a guard, a hook or a data step made, or `None` for each other
/// request. A token works in a hook (ruling 23: each call kind but a guard and the load); a code does not.
pub(crate) fn secret_in_lease(
    scope: &CallScope,
    text: &str,
    pool: &Pool,
    who: (&PackageName, &Arc<PackageAccess>, &PackageGrants),
) -> Option<String> {
    if !text.contains("\"token.") && !text.contains("\"code.") {
        return None;
    }
    let Parsed { name, request: Request::Secret(secret), .. } = parse((text, None), None, (who.0, who.1), None).ok()? else {
        return None;
    };
    let answer = match (scope, &secret) {
        (CallScope::Hook, Secret::Sign { .. } | Secret::Verify { .. }) => token_value(pool, who.0, &name, &secret),
        (CallScope::Hook, _) => Err(unavailable(&name, CODES_NOT_HERE)),
        (CallScope::Guard { .. }, _) => {
            Err(unavailable(&name, "a guard reads the request; it cannot sign or verify a token, or issue or redeem a code"))
        }
        (CallScope::DataStep, _) => Err(unavailable(&name, "a data step has only ctx.sql: tokens and codes are not available")),
        (CallScope::Seat, _) => Err(unavailable(&name, SEAT_IS_PURE)),
        (CallScope::Outside | CallScope::InTransaction { .. }, _) => Err(unavailable(&name, "the request is not of a guard or a hook")),
    };
    Some(answer.map_or_else(|refusal| error_text(&refusal), |value| value.to_string()))
}

/// Turns one request of a guard or a hook into a `TxRequest`, or gives the refusal as the answer text. A guard reads
/// as its user (`get` and `find` only); a hook reads and writes in the transaction of its write. A request of the
/// global `db`, a `tx` request and the begin or end of a transaction are refused. `memory_bytes` is the memory limit of
/// the runtime of the call (`RuntimeSettings::memory_bytes`): it bounds each read (owner answer O3).
pub(crate) fn hook_request(
    scope: &CallScope,
    request: (&str, Option<&[u8]>),
    schema: Option<&Schema>,
    who: (&PackageName, &Arc<PackageAccess>, &PackageGrants),
    memory_bytes: Option<NonZeroU64>,
) -> Result<TxRequest, String> {
    if crate::yjs::request_of(request.0).is_some() {
        return Err(error_text(&unavailable("yjs", "a guard, a hook, a seat rule and a data step have no yjs")));
    }
    let parsed = match parse(request, schema, (who.0, who.1), memory_bytes) {
        Ok(parsed) => parsed,
        // A seat rule learns nothing from a request, not even why its form is wrong.
        Err(_) if matches!(scope, CallScope::Seat) => return Err(error_text(&unavailable("a request", SEAT_IS_PURE))),
        Err(refusal) => return Err(error_text(&refusal)),
    };
    let refuse = |refusal: DbError| Err(error_text(&refusal));
    let name = parsed.name.as_str();
    if matches!(scope, CallScope::Seat) {
        return refuse(unavailable(name, SEAT_IS_PURE));
    }
    if parsed.key.is_some() {
        return refuse(invalid(name, "only a job run has write keys"));
    }
    match (scope, parsed.view, parsed.request) {
        (_, View::Route | View::Admin, _) => refuse(unavailable(name, "the views route and admin work only in a route call")),
        // `Lease::serve` answers a request of `tokens` or `codes` before it comes here (`secret_in_lease`).
        (_, _, Request::Secret(_)) => refuse(unavailable(name, "tokens and codes are not served as a request of the database")),
        (_, _, Request::PackageSecret { .. }) => {
            refuse(unavailable(name, "a guard, a hook or a data step reads no secret: secrets.get works in a route, a job or an after run"))
        }
        (_, _, Request::Seed { .. }) => refuse(unavailable(name, "only the transaction of a seed can send a seed request")),
        (_, _, Request::BuildDone) => refuse(unavailable(name, ONLY_A_BUILD_HOOK)),
        (_, _, Request::AuditLog { .. }) => refuse(unavailable(
            name,
            "a guard, a hook or a data step does not read the audit log: read it in a route, a job or an after run",
        )),
        // A guard, a hook and a data step read on the connection of their write (ruling 4 of plan user-sql-read).
        (_, _, Request::Read(_)) => refuse(unavailable(name, NO_READ_IN_A_LEASE)),
        // A guard, a `before` hook, a `beforeCommit` hook and a data step run inside a write that can still roll back, and
        // the lease cannot hold a message to its commit: a message must not tell about a write that rolled back (spec
        // ruling 11).
        (_, _, Request::Publish { .. }) => refuse(unavailable(
            name,
            "a guard, a before hook, a beforeCommit hook and a data step cannot publish: publish in an after hook, or in db.transaction",
        )),
        (CallScope::Guard { .. } | CallScope::Hook, View::Global, _) => {
            refuse(unavailable(name, "db is not available in a guard or a hook: use ctx.db; the call holds the single writer"))
        }
        (CallScope::Guard { .. } | CallScope::Hook, View::Transaction, _) => {
            refuse(unavailable(name, "a guard or a hook has no db.transaction"))
        }
        (CallScope::Guard { .. } | CallScope::Hook, _, Request::Begin | Request::Commit | Request::Rollback) => {
            refuse(unavailable(name, "a guard or a hook cannot open or end a transaction"))
        }
        (CallScope::Guard { user }, _, Request::Data(TxRequest::Get { collection, id, fields, memory_bytes, .. })) => {
            Ok(TxRequest::Get { authority: Authority::User(user.clone()), collection, id, fields, memory_bytes })
        }
        (CallScope::Guard { user }, _, Request::Data(TxRequest::Find { collection, filter, order, limit, expand, shape, .. })) => {
            Ok(TxRequest::Find { authority: Authority::User(user.clone()), collection, filter, order, limit, expand, shape })
        }
        (CallScope::Guard { .. }, _, Request::Data(TxRequest::Kv(_))) => {
            refuse(unavailable(name, "a guard reads the request; it cannot read or change KV"))
        }
        (CallScope::Guard { .. }, _, Request::Data(_)) => {
            refuse(unavailable(name, "a guard reads as the user of the write; it can only get and find"))
        }
        (CallScope::DataStep, View::Global | View::Transaction, _) => {
            refuse(unavailable(name, "a data step has only ctx.sql: db is not available (the migration has no record API)"))
        }
        (CallScope::DataStep, _, Request::Begin | Request::Commit | Request::Rollback) => {
            refuse(unavailable(name, "a data step runs in the transaction of the migration: it cannot open or end one"))
        }
        // The views and the shape of the request are checked above, so the grant check comes last; a data step needs no
        // grant (ruling 7).
        (CallScope::Hook, _, Request::Data(request)) => match refuse_ungranted(&request, name, who.0, who.2) {
            Ok(()) => Ok(request),
            Err(refusal) => refuse(refusal),
        },
        (CallScope::DataStep, _, Request::Data(request)) => Ok(request),
        (CallScope::Seat, ..) => refuse(unavailable(name, SEAT_IS_PURE)),
        (CallScope::Outside | CallScope::InTransaction { .. }, ..) => refuse(unavailable(name, "the request is not of a guard or a hook")),
    }
}

/// Runs `work` on tokio's blocking pool. A panic of the work is a server error.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, DbError> + Send + 'static) -> Result<T, DbError> {
    // The work runs in the context of its call (its span and its subscriber), as the writer does.
    let context = crate::TraceContext::capture();
    match ferrobase_log::spawn_blocking(move || context.run(work)).await {
        Ok(result) => result,
        Err(cause) => Err(error("server_error", format!("a database call of server code failed: {cause}"))),
    }
}

/// Serves one request of a call on a shared thread, and changes `scope` at the begin and the end of a transaction.
/// The answer is the JSON text for the JS half.
/// After a divergence of the job run, each answer says so (`diverged: true`): the JS half then makes the ids of the
/// rest of the run random (spec 11.4).
/// A request of `yjs` carries its bytes (an update) and can answer with bytes (a state); the bytes of another request
/// are its payload (the payload of an `enqueue`).
pub(crate) async fn serve_outside(
    (scope, reads): (&mut CallScope, &mut UserReads),
    outside: &Outside,
    (request, bytes): (&str, Option<Bytes>),
) -> (String, Option<Bytes>) {
    match crate::yjs::request_of(request) {
        Some(message) => {
            let (text, bytes) = crate::yjs::serve(scope, outside, message, bytes).await;
            let diverged = outside.job.as_ref().is_some_and(JobRun::has_diverged);
            (if diverged { with_diverged(text) } else { text }, bytes)
        }
        None => (serve_database((scope, reads), outside, (request, bytes.as_deref())).await, None),
    }
}

/// One request of the database primitive that is not of `yjs`.
async fn serve_database(
    (scope, reads): (&mut CallScope, &mut UserReads),
    outside: &Outside,
    (request, payload): (&str, Option<&[u8]>),
) -> String {
    #[cfg(feature = "test-support")]
    if let Some(answer) = test_memory(outside, request) {
        return answer;
    }
    #[cfg(feature = "test-support")]
    if request.contains(r#""op":"enqueue""#) {
        outside.pool.note_for_tests(&format!("enqueue_request:{request}"));
    }
    let schema = outside.database.schema();
    let who = (&outside.package, &outside.access);
    let ruled = match parse((request, payload), Some(&schema), who, read_memory(outside.memory_bytes)) {
        Ok(mut parsed) => match fresh_caller(outside, &parsed).await {
            Ok(fresh) => route_rules(scope, outside, &mut parsed, fresh.as_ref())
                .and_then(|()| refuse_ungranted_sql(&parsed.request, &parsed.name, &outside.package, &outside.grants))
                .map(|()| parsed),
            Err(refusal) => Err(refusal),
        },
        Err(refusal) => Err(refusal),
    };
    let diverged = || outside.job.as_ref().is_some_and(JobRun::has_diverged);
    let text = match ruled {
        Ok(parsed) => match serve_parsed((scope, reads), outside, parsed).await {
            Answer::Reply(reply) => {
                // The commit of a `db.transaction` gives its sequence here; a write or a raw statement outside a
                // transaction records its own (`outside_request`).
                if let TxReply::Committed(seq) = &reply {
                    outside.note_commit(*seq);
                }
                reply_text(&reply)
            }
            Answer::Replayed(result) => json!({ "replayed": result }).to_string(),
            Answer::Text(text) => text,
            // A write reply says `diverged` itself, in its one serialization.
            Answer::Written(written) => return written_text(&written, diverged(), outside.memory_bytes),
        },
        Err(refusal) => reply_text(&TxReply::Failed(refusal)),
    };
    if diverged() { with_diverged(text) } else { text }
}

/// The answer `text` of a run that diverged and that is not a write reply, with `diverged: true`. It keeps the default
/// form: only a write reply is read by `parseWritten` and measured by the guard, so only it is ASCII (ruling R44 of
/// g118). An answer that ferrobase_json refuses (a stored row with a token key of serde_json), or that is not a JSON
/// object, fails closed as `server_error` and keeps the flag: without it, the JS half would give the rest of the run the
/// ids of the first run.
fn with_diverged(text: String) -> String {
    let mut answer = match ferrobase_json::from_str::<Map<String, Value>>(&text) {
        Ok(answer) => answer,
        Err(cause) => error_map(&error("server_error", format!("the answer cannot be sent to server code: {cause}"))),
    };
    answer.insert("diverged".to_string(), Value::Bool(true));
    Value::Object(answer).to_string()
}

/// The answer to the request `{"op":"test.memory"}` of the tests (feature `test-support`): the memory limit of the
/// call, `{"memoryBytes": n}`. `None` for each other request.
#[cfg(feature = "test-support")]
fn test_memory(outside: &Outside, request: &str) -> Option<String> {
    let value: Value = ferrobase_json::from_str(request).ok()?;
    (value.get("op")?.as_str()? == "test.memory").then(|| json!({ "memoryBytes": outside.memory_bytes }).to_string())
}

/// The answer to a request of a call outside a hook.
enum Answer {
    /// A reply of the database.
    Reply(TxReply),
    /// The begin of a `db.transaction` of a job run whose key holds an answer: the JSON text of the result of its
    /// callback in the run that committed it. The callback does not run again (spec 11.4).
    Replayed(String),
    /// The answer text of a request of `tokens` or `codes`.
    Text(String),
    /// A committed record write outside a transaction, with its sequence (`written_text`).
    Written(Written),
}

async fn serve_parsed((scope, reads): (&mut CallScope, &mut UserReads), outside: &Outside, parsed: Parsed) -> Answer {
    let Parsed { name, view, request, key, result, generated, bound, actor, .. } = parsed;
    let (in_transaction, transaction_key, again) = match scope {
        CallScope::InTransaction { tx, key, again, .. } => (Some(tx.clone()), key.clone(), *again),
        CallScope::Outside => (None, None, false),
        CallScope::Guard { .. } | CallScope::Hook | CallScope::Seat | CallScope::DataStep => {
            return Answer::Reply(TxReply::Failed(unavailable(&name, "a guard, a hook or a data step is served by its lease")));
        }
    };
    // A read while the call holds a transaction is refused, also a request of a read that opened before it (ruling 4).
    // The end of a read and the close of its stream only give resources back, so they are served in a transaction too.
    if let Request::Read(read) = request {
        let releases = matches!(read.kind, ReadKind::End { .. } | ReadKind::Close { .. });
        let answer = match in_transaction {
            Some(_) if !releases => Err(unavailable(&name, NO_READ_IN_A_TRANSACTION)),
            _ => serve_read(reads, outside, &name, view, read).await,
        };
        return Answer::Text(answer.map_or_else(|refusal| error_text(&refusal), |value| value.to_string()));
    }
    // A token takes no table and a code is no part of a transaction, so neither goes to the handle of an open transaction.
    let request = match request {
        Request::Secret(secret) => return Answer::Text(serve_secret(outside, &name, view, in_transaction.is_some(), secret).await),
        Request::PackageSecret { key } => return Answer::Text(serve_package_secret(outside, &name, &key).await),
        Request::Seed { mark, collection, id } => {
            return Answer::Reply(serve_seed(outside, &name, view, in_transaction, (mark, collection, id)).await);
        }
        Request::Publish { channel, data } => return Answer::Reply(serve_publish(scope, outside, &name, &channel, data)),
        Request::BuildDone => return Answer::Reply(serve_build_done(outside, &name, view, in_transaction).await),
        Request::AuditLog { authority, query } => {
            return Answer::Text(serve_audit_log(outside, &name, in_transaction.is_some(), authority, query).await);
        }
        request => request,
    };
    let mut cross = None;
    if let Request::Data(TxRequest::Enqueue(job)) = &request {
        if let Err(refusal) = check_enqueue(&outside.registrations, job) {
            return Answer::Reply(TxReply::Failed(refusal));
        }
        cross = CrossEnqueue::of(&outside.package, job);
    }
    // The writes of a job run that take a key (plan 2, Task 2B): a record write and an event outside a transaction, and
    // the begin of a transaction. Each takes its order number when its request comes, also when the writer never runs it.
    let keyed = in_transaction.is_none()
        && view != View::Transaction
        && matches!(request, Request::Begin | Request::Data(TxRequest::Write { .. } | TxRequest::AuditEvent(_)));
    if key.is_some() && !(keyed && outside.job.is_some()) {
        return Answer::Reply(TxReply::Failed(invalid(&name, "only a write or a transaction of a job run has a key")));
    }
    let job_key = if keyed { outside.job.as_ref().and_then(|run| run.key(key)) } else { None };
    let reply = match (in_transaction, view, request) {
        // Served above: this arm is a defect of this function, and it answers with an error.
        (_, _, Request::Secret(_)) => TxReply::Failed(invalid(&name, "a request of tokens or codes was not served first")),
        (_, _, Request::PackageSecret { .. }) => TxReply::Failed(invalid(&name, "a request of a secret was not served first")),
        (_, _, Request::Seed { .. }) => TxReply::Failed(invalid(&name, "a seed request was not served first")),
        (_, _, Request::Publish { .. }) => TxReply::Failed(invalid(&name, "a publish request was not served first")),
        (_, _, Request::BuildDone) => TxReply::Failed(invalid(&name, "the end of a build hook was not served first")),
        (_, _, Request::AuditLog { .. }) => TxReply::Failed(invalid(&name, "a read of the audit log was not served first")),
        (_, _, Request::Read(_)) => TxReply::Failed(invalid(&name, "a read request was not served first")),
        (Some(tx), View::Transaction, Request::Data(request)) => {
            let ids = match scope {
                CallScope::InTransaction { ids, .. } => std::mem::take(ids),
                _ => RunIds::default(),
            };
            match job_write(outside, again, request, generated, ids).await {
                Ok((request, taken)) => {
                    if let CallScope::InTransaction { ids, .. } = scope {
                        *ids = taken;
                    }
                    on_handle(tx, request, outside).await
                }
                Err(refusal) => TxReply::Failed(refusal),
            }
        }
        (Some(tx), View::Transaction, Request::Commit) => {
            // B1: the scope holds the publishes of the transaction; they leave it with the scope, and go out only after
            // the commit is done, so the hub sees the commit before the message. A failed commit drops them, and so does
            // the drop of this future (the call ended).
            let (published, made) = match std::mem::replace(scope, CallScope::Outside) {
                CallScope::InTransaction { published, ids, .. } => (published, ids.made),
                _ => (Vec::new(), Vec::new()),
            };
            // G130: a transaction at an order number compares its hash with its stored key before it commits.
            let transaction_key = match transaction_key {
                // A divergence at the begin: the run takes it here, so that the ids of the transaction are those of its
                // place, which a run again makes too.
                Some(key @ JobWriteKey::Replace { .. }) => {
                    diverge(outside, &key);
                    Some(key)
                }
                Some(key @ JobWriteKey::Order { .. }) => {
                    match on_handle_unclaimed(tx.clone(), TxRequest::JobCheck { key: key.clone() }).await {
                        TxReply::JobChecked(JobChecked::New) => Some(key),
                        TxReply::JobChecked(JobChecked::Fresh) => Some(key.replacing_place()),
                        TxReply::JobChecked(JobChecked::Differs) => {
                            diverge(outside, &key);
                            Some(key.replacing_place())
                        }
                        TxReply::JobChecked(JobChecked::Same(stored)) => {
                            // The publishes of this run go with its writes: the first run sent them.
                            return match on_handle(tx, TxRequest::Rollback, outside).await {
                                TxReply::Done => Answer::Replayed(stored),
                                other => Answer::Reply(other),
                            };
                        }
                        TxReply::JobChecked(JobChecked::Refused(refusal)) => {
                            let _rolled_back = on_handle(tx, TxRequest::Rollback, outside).await;
                            return Answer::Reply(TxReply::Failed(refusal));
                        }
                        other => return Answer::Reply(other),
                    }
                }
                own => own,
            };
            let commit = transaction_key.map(|key| {
                let key = key.with_ids(made);
                let key = match &outside.job {
                    Some(run) => run.cut(key),
                    None => key,
                };
                JobCommit { key, result: result.unwrap_or_else(|| "null".to_string()) }
            });
            let reply = on_handle(tx, TxRequest::Commit { key: commit }, outside).await;
            if matches!(reply, TxReply::Committed(_)) {
                deliver_published(outside, published);
                if let Some(trigger) = outside.trigger() {
                    trigger.committed();
                }
            }
            reply
        }
        (Some(tx), View::Transaction, Request::Rollback) => {
            if let Some(key @ JobWriteKey::Replace { .. }) = &transaction_key {
                diverge(outside, key);
            }
            *scope = CallScope::Outside;
            on_handle(tx, TxRequest::Rollback, outside).await
        }
        (Some(_), _, _) => TxReply::Failed(unavailable(&name, HOLDS_THE_WRITER)),
        (None, View::Transaction, _) | (None, _, Request::Commit | Request::Rollback) => {
            TxReply::Failed(error("transaction_closed", format!("{name}: the transaction has ended")))
        }
        (None, _, Request::Begin) => {
            let job_key = match stored_transaction(outside, job_key).await {
                Ok(Stored::Answer(result)) => return Answer::Replayed(result),
                Ok(Stored::Begin(job_key)) => job_key,
                Err(refusal) => return Answer::Reply(TxReply::Failed(refusal)),
            };
            // Read before the transaction holds the writer.
            let ids = match RunIds::at(&outside.database, outside.job.as_ref(), job_key.as_ref()).await {
                Ok(ids) => ids,
                Err(refusal) => return Answer::Reply(TxReply::Failed(refusal)),
            };
            if let Some(trigger) = outside.trigger() {
                trigger.begun();
            }
            match begin(outside, actor.as_ref(), bound.is_some()).await {
                Ok(tx) => {
                    let tx = Arc::new(tx);
                    let marked = match &job_key {
                        Some(key) if key.number().is_some() => {
                            on_handle_unclaimed(tx.clone(), TxRequest::JobBegin { key: key.clone() }).await
                        }
                        _ => TxReply::Allowed(false),
                    };
                    match marked {
                        TxReply::Allowed(again) => {
                            *scope = CallScope::InTransaction { tx, key: job_key, again, ids, bound, published: Vec::new() };
                            TxReply::Done
                        }
                        other => other,
                    }
                }
                Err(refusal) => TxReply::Failed(refusal),
            }
        }
        // A record write keeps the sequence of its commit for its answer (`written_text`).
        (None, _, Request::Data(TxRequest::Write { authority, ops, records })) => {
            let origin = write_origin(outside, actor.as_ref());
            let target = Target { authority, origin, ops, records, key: job_key, run: outside.job.clone(), generated };
            return match outside_write(outside, target).await {
                Ok(written) => Answer::Written(written),
                Err(refusal) => Answer::Reply(TxReply::Failed(refusal)),
            };
        }
        (None, _, Request::Data(request)) => outside_request(outside, request, job_key, actor.as_ref()).await,
    };
    if let Some(cross) = cross {
        cross.log(&outside.package, &reply, &outside.origin.request_id);
    }
    Answer::Reply(reply)
}

/// Refuses an enqueue of a job that its package does not define in this generation: a package that is not installed or has
/// no server code defines none, and the job of a `yjs.onAppend` trigger is not one that server code may enqueue. The JS
/// half knows only the jobs of the package of the call, and a request can skip it.
pub(crate) fn check_enqueue(registrations: &crate::Registrations, job: &NewJob) -> Result<(), DbError> {
    let defined = PackageName::parse(&job.package).is_ok_and(|package| registrations.defines(&package, &job.name));
    if defined {
        return Ok(());
    }
    Err(error("unknown_job", format!("jobs.enqueue: the package {} defines no job named {}", job.package, job.name)))
}

/// An enqueue for another package than the one of the call, which the log names: that package runs the job with its own
/// grants.
pub(crate) struct CrossEnqueue {
    target: String,
    job: String,
}

impl CrossEnqueue {
    pub(crate) fn of(caller: &PackageName, job: &NewJob) -> Option<CrossEnqueue> {
        (job.package != caller.as_str()).then(|| CrossEnqueue { target: job.package.clone(), job: job.name.clone() })
    }

    /// Writes the line when `reply` has the id of the job. In a transaction the job exists only when it commits.
    pub(crate) fn log(&self, caller: &PackageName, reply: &TxReply, request_id: &str) {
        if let TxReply::Enqueued(job_id) = reply {
            tracing::info!(
                package = caller.as_str(),
                target = %self.target,
                job = %self.job,
                job_id = %job_id,
                request_id,
                "job_enqueued_cross: a package enqueued a job of another package"
            );
        }
    }
}

/// `db.auditLog(query)` outside a transaction, on a reader: full authority reads each row (`AuditReader::All`); a user
/// reads as the reader of its users row, which the data layer reads in the read transaction of the page. While a
/// transaction of the call is open the call holds the writer, and the read is refused, as each read of `db` is.
async fn serve_audit_log(outside: &Outside, name: &str, in_transaction: bool, authority: Authority, query: AuditQuery) -> String {
    if in_transaction {
        return error_text(&unavailable(name, HOLDS_THE_WRITER));
    }
    let database = outside.database.clone();
    let page = blocking(move || {
        let page = match &authority {
            Authority::Full => database.audit_log(AuditReader::All, &query),
            Authority::User(user) => database.audit_log_as(user.id.as_str(), &query),
        };
        page.map_err(|refusal| DbError::from(&refusal))
    })
    .await;
    match page.and_then(|page| serde_json::to_string(&page).map_err(|cause| error("server_error", format!("{name}: {cause}")))) {
        Ok(text) => text,
        Err(refusal) => error_text(&refusal),
    }
}

/// The collections that the statements of `read` read so far, as their addresses.
fn read_collections(read: &UserRead) -> Vec<String> {
    read.collections().iter().map(ToString::to_string).collect()
}

/// Serves one request of a read as a user (`ctx.db.read`, plan user-sql-read) outside a transaction: the answer object,
/// or the refusal. The user is the one of the view, never a text of the request: `route_rules` made it the caller for
/// `ctx.db` of a route; `db.as(user)` and `ctx.admin.db.as(user)` name it. Full authority has no read. A request names
/// its read by its number, and only a read of this call that the same package began as the same user answers.
async fn serve_read(reads: &mut UserReads, outside: &Outside, name: &str, view: View, read: ReadRequest) -> Result<Value, DbError> {
    match view {
        View::Context => return Err(unavailable(name, NO_READ_IN_A_LEASE)),
        View::Transaction => return Err(unavailable(name, NO_READ_IN_A_TRANSACTION)),
        _ => {}
    }
    let Authority::User(user) = read.authority else { return Err(unavailable(name, NO_READ_WITH_FULL_AUTHORITY)) };
    #[cfg(feature = "test-support")]
    outside.pool.note_for_tests(&format!("read:{}", read.kind.name()));
    let package = &outside.package;
    match read.kind {
        ReadKind::Begin { hold } => {
            reads.check_room(name)?;
            let database = outside.database.clone();
            let scope = SqlScope { package: package.clone(), access: outside.access.clone() };
            let options = ReadOptions {
                hold: hold.unwrap_or_else(|| outside.pool.read_hold(DEFAULT_READ_HOLD)),
                // A raised route call reads as much as its memory holds (ruling 17 of user-sql-read).
                cap_bytes: outside.memory_bytes,
            };
            let id = user.id.clone();
            // A new read can open a reader connection: not on an async worker.
            let begun = blocking(move || database.begin_user_read(user, scope, options)).await?;
            Ok(json!({ "read": reads.add(begun, package.clone(), id) }))
        }
        ReadKind::All { read, pieces, values, timeout } => {
            let open = reads.get(read, package, &user.id, name)?;
            let rows = open.all(pieces, values, timeout.unwrap_or_else(|| outside.pool.read_statement())).await?;
            Ok(json!({ "rows": rows, "collections": read_collections(open) }))
        }
        ReadKind::Explain { read, pieces, values } => {
            let rows = reads.get(read, package, &user.id, name)?.explain(pieces, values).await?;
            Ok(json!({ "rows": rows }))
        }
        ReadKind::Open { read, pieces, values, timeout } => {
            let open = reads.get(read, package, &user.id, name)?;
            open.open(pieces, values, timeout.unwrap_or_else(|| outside.pool.read_statement())).await?;
            Ok(json!({ "done": true, "collections": read_collections(open) }))
        }
        ReadKind::Next { read, batch } => {
            let open = reads.get(read, package, &user.id, name)?;
            let rows = open.next(batch.unwrap_or(DEFAULT_STREAM_BATCH)).await?;
            Ok(json!({ "rows": rows, "collections": read_collections(open) }))
        }
        ReadKind::Close { read } => {
            reads.get(read, package, &user.id, name)?.close().await?;
            Ok(json!({ "done": true }))
        }
        ReadKind::End { read } => {
            reads.take(read, package, &user.id, name)?.end().await;
            Ok(json!({ "done": true }))
        }
    }
}

/// The refusal of `build.done` from a call that is not the build hook of its package.
const ONLY_A_BUILD_HOOK: &str = "only a build hook can end a build hook, in its own transaction";

/// `build.done`: the done-mark of a build hook, on its open transaction, for the package and the build of the call. Any
/// other call, another package, and a request outside the transaction get `unavailable_here`.
async fn serve_build_done(outside: &Outside, name: &str, view: View, in_transaction: Option<Arc<TxHandle>>) -> TxReply {
    let (Some((package, build_id)), Some(tx), View::Transaction) = (&outside.build, in_transaction, view) else {
        return TxReply::Failed(unavailable(name, ONLY_A_BUILD_HOOK));
    };
    if *package != outside.package {
        return TxReply::Failed(unavailable(name, ONLY_A_BUILD_HOOK));
    }
    on_handle(tx, TxRequest::BuildDone { package: package.clone(), build_id: build_id.clone() }, outside).await
}

/// `seed.owned` and `seed.mark` of `ctx.put` (plan 4d, ruling 26): served on the open transaction of a seed call, for the
/// package of the request and the environment and run of the attempt. Any other call, a seed outside its transaction, and
/// a request that names another view get `unavailable_here`.
async fn serve_seed(
    outside: &Outside,
    name: &str,
    view: View,
    in_transaction: Option<Arc<TxHandle>>,
    (mark, collection, id): (bool, CollectionName, RowId),
) -> TxReply {
    let Some(run) = &outside.seed else {
        return TxReply::Failed(unavailable(name, "only a seed can send a seed request"));
    };
    let (Some(tx), View::Transaction) = (in_transaction, view) else {
        return TxReply::Failed(unavailable(name, "a seed request works only in the db.transaction of a seed"));
    };
    let (package, env) = (outside.package.clone(), run.env.as_str().to_string());
    let request = if mark {
        TxRequest::SeedMark { package, env, collection, id, run: run.run }
    } else {
        TxRequest::SeedOwned { package, env, collection, id }
    };
    on_handle(tx, request, outside).await
}

/// `channels.publish` (plan 2d-2, Task 6): the checks of `check_publish` on the table of the generation of the call, for
/// the package of the request. Outside a transaction the message goes to the channel service at once. Inside
/// `db.transaction` it waits in the scope, and the commit hands it on after `TxReply::Committed` (ruling 6): a rollback,
/// a failed commit and the drop of the scope drop it. A transaction holds at most `AppChannels::queue_messages`
/// publishes (ruling AG): one more is `rate_limited`. With no channel service: `unavailable_here`.
fn serve_publish(scope: &mut CallScope, outside: &Outside, name: &str, channel: &str, data: Value) -> TxReply {
    let Some(service) = outside.pool.channels() else {
        return TxReply::Failed(unavailable(name, "no channel service is attached to this server"));
    };
    let (channel, key) =
        match crate::channels::check_publish(&outside.registrations, &outside.package, channel, &data, service.max_message_bytes()) {
            Ok(checked) => checked,
            Err(refusal) => return TxReply::Failed(refusal),
        };
    match scope {
        CallScope::InTransaction { published, .. } => {
            let bound = service.queue_messages();
            if published.len() >= bound {
                let message = format!("{name}: one db.transaction holds at most {bound} publishes until its commit");
                return TxReply::Failed(error("rate_limited", message));
            }
            published.push((channel, key, data));
        }
        _ => service.publish(&channel, key.as_deref(), data),
    }
    TxReply::Done
}

/// Hands the publishes of a transaction that committed to the channel service, in their order (ruling 6).
fn deliver_published(outside: &Outside, published: Vec<(String, Option<String>, Value)>) {
    if published.is_empty() {
        return;
    }
    // `serve_publish` held them only with a service attached, and a pool does not lose its service.
    let Some(service) = outside.pool.channels() else { return };
    for (channel, key, data) in published {
        service.publish(&channel, key.as_deref(), data);
    }
}

/// What the key of a `db.transaction` of a job run holds at its begin.
enum Stored {
    /// The JSON text of the result of the callback: the transaction committed in an earlier run.
    Answer(String),
    /// Nothing for this transaction: it begins, with this key (none after a divergence).
    Begin(Option<JobWriteKey>),
}

/// Looks the key of a `db.transaction` of a job run up at its begin, before its callback runs (spec 11.4), on a reader
/// connection: for an own key a stored answer is the answer, and the callback does not run again; a stored refusal is
/// the refusal. A record write or an event write at an order number is a divergence, and the commit of the transaction
/// replaces its key. A stored transaction at an order number runs again, and its hash is compared at its commit (G130).
async fn stored_transaction(outside: &Outside, key: Option<JobWriteKey>) -> Result<Stored, DbError> {
    let key = match key {
        // After a divergence the key is not read: the commit replaces what it holds.
        None | Some(JobWriteKey::Replace { .. }) => return Ok(Stored::Begin(key)),
        Some(key) => key,
    };
    let database = outside.database.clone();
    let looked = key.clone();
    let stored = blocking(move || database.stored_job_transaction(&looked).map_err(|cause| DbError::from(&cause))).await?;
    match stored {
        None => Ok(Stored::Begin(Some(key))),
        Some(Ok(result)) => Ok(Stored::Answer(result)),
        Some(Err(refusal)) => {
            let refusal = DbError::from(&refusal);
            // Another write is at the place: the transaction replaces its key. The run diverges at the end of the
            // transaction (`diverge`), not now.
            if refusal.code == "key_reused" && key.number().is_some() {
                Ok(Stored::Begin(Some(key.replacing_place())))
            } else {
                Err(refusal)
            }
        }
    }
}

/// A request on the handle of the open transaction, on the blocking pool, with the claim of the request: at the end of
/// the call, a request that the writer has not begun does not run, and a `Commit` that the call abandons before the
/// commit step rolls back (`TxHandle::request_claimed`).
pub(crate) async fn on_handle(tx: Arc<TxHandle>, request: TxRequest, outside: &Outside) -> TxReply {
    on_handle_claimed(tx, request, outside.claim.clone()).await
}

/// [`on_handle`] with its own claim. A claim is for one request of the handle, so a primitive request that asks the
/// handle more than one time (`yjs`: a load, then an append) makes a claim for each ask.
pub(crate) async fn on_handle_claimed(tx: Arc<TxHandle>, request: TxRequest, claim: Arc<WriteClaim>) -> TxReply {
    let claim = AbandonOnDrop(claim);
    let held = claim.0.clone();
    let answer = blocking(move || Ok(tx.request_claimed(request, held))).await.unwrap_or_else(TxReply::Failed);
    drop(claim);
    answer
}

/// A request of a job transaction that changes nothing (`JobBegin`, `JobCheck`), with no claim: the claim of the
/// request of the call begins one time, and the `Commit` or the `Rollback` after it takes it.
async fn on_handle_unclaimed(tx: Arc<TxHandle>, request: TxRequest) -> TxReply {
    blocking(move || Ok(tx.request(request))).await.unwrap_or_else(TxReply::Failed)
}

/// The refusal of a session that did not come in time.
fn busy(what: &str) -> DbError {
    error("server_busy", format!("no write runtime was free in time for the hooks of this {what}"))
}

/// A flag that its drop sets: the future that holds it (the request of a call) was dropped, so the call went away. The
/// blocking task of the request reads a clone of the flag.
struct Gone(Arc<AtomicBool>);

impl Gone {
    fn new() -> Gone {
        Gone(Arc::new(AtomicBool::new(false)))
    }
}

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The claim of a write of a request, which its drop abandons: the future that holds it (the request of a call) ended
/// or was dropped. After the answer this changes nothing. A drop before the answer is an end of the call that cannot
/// wait (`WriteClaim::abandon`): a write that the writer has not begun does not run, and a begun one rolls back at its
/// commit step. (At the limit of the call, `Place::attempt` gives the claim up first and waits for a begun write.)
struct AbandonOnDrop(Arc<WriteClaim>);

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        self.0.abandon();
    }
}

/// `db.transaction` (spec 8.5, the lock order of spec 8.2): the server session first (a wait that holds no thread, spec
/// 7.5); then the command to the writer, whose "begun" the caller awaits. When the call ends first (its future is
/// dropped), the blocking task drops the handle as soon as the writer gives it, and the writer rolls the transaction
/// back. `actor` is the user that `db.withActor` named for the commit of the transaction. `bound` (a transaction of a
/// route's `ctx.db`) makes it a transaction of the caller's rules, which its `beforeCommit` and `after` hooks see as the
/// authority `user`; else it has full authority.
async fn begin(outside: &Outside, actor: Option<&ferrobase_data::UserId>, bound: bool) -> Result<TxHandle, DbError> {
    let pool = &outside.pool;
    let session: Box<dyn HookSession> = match pool.server_session(SessionFor::Transaction, outside.ends).await {
        Ok(Some(lease)) => Box::new(lease),
        Ok(None) => pool.no_hooks_session(),
        Err(_) => return Err(busy("transaction")),
    };
    let gone = Gone::new();
    let (flag, database, origin) = (gone.0.clone(), outside.database.clone(), write_origin(outside, actor));
    let begun = blocking(move || {
        let authority = if bound { ferrobase_data::HookAuthority::User } else { ferrobase_data::HookAuthority::Full };
        let handle = database.transaction_for(origin, authority, session).map_err(|cause| DbError::from(&cause))?;
        if flag.load(Ordering::SeqCst) {
            drop(handle);
            return Err(error("hook_timeout", "the call ended before its transaction began"));
        }
        Ok(handle)
    })
    .await;
    drop(gone);
    begun
}

/// The origin of a write of the call: the origin of the call, with the user that `db.withActor` named as its actor.
fn write_origin(outside: &Outside, actor: Option<&ferrobase_data::UserId>) -> Origin {
    match actor {
        Some(actor) => Origin { actor: Some(actor.clone()), ..outside.origin.clone() },
        None => outside.origin.clone(),
    }
}

/// A record write of a call outside a transaction, through a server session (`write`). At the limit of the call, the
/// call gives the claim up: before the writer begins the write, the blocking task then writes nothing, and a write that
/// waits for the writer does not run; after it, the end of the call waits for this future (`Place::attempt`). When this
/// future is dropped another way, the drop abandons the claim.
async fn outside_write(outside: &Outside, target: Target) -> Result<Written, DbError> {
    let claim = AbandonOnDrop(outside.claim.clone());
    let held = claim.0.clone();
    let written = write(outside.pool.clone(), outside.database.clone(), target, outside.ends, held).await;
    drop(claim);
    if let Ok(written) = &written {
        outside.note_commit(written.seq);
    }
    written
}

/// A request of a call outside a transaction, other than a record write (`outside_write`): a read on a reader
/// connection, an enqueue, a KV operation, a raw statement or an audit event. `key` is the key of an audit event of a job
/// run; `actor` the user that `db.withActor` named for a raw statement or an event.
async fn outside_request(
    outside: &Outside,
    request: TxRequest,
    key: Option<JobWriteKey>,
    actor: Option<&ferrobase_data::UserId>,
) -> TxReply {
    let database = outside.database.clone();
    let answer = match request {
        TxRequest::Get { authority, collection, id, fields, memory_bytes } => {
            blocking(move || {
                database
                    .get_record_shaped(&authority, &collection, &id, fields.as_deref(), memory_bytes)
                    .map(TxReply::Record)
                    .map_err(|cause| DbError::from(&cause))
            })
            .await
        }
        TxRequest::Find { authority, collection, filter, order, limit, expand, shape } => {
            blocking(move || {
                let query = FindQuery { filter: filter.as_ref(), order: &order, limit, expand: expand.as_ref(), shape: &shape };
                database.find_records_shaped(&authority, &collection, &query).map(TxReply::Records).map_err(|cause| DbError::from(&cause))
            })
            .await
        }
        TxRequest::Aggregate { authority, collection, filter, query } => {
            blocking(move || {
                database
                    .aggregate_records(&authority, &collection, filter.as_ref(), &query)
                    .map(TxReply::Groups)
                    .map_err(|cause| DbError::from(&cause))
            })
            .await
        }
        TxRequest::Check { user, operation, collection, record, set } => {
            blocking(move || {
                database
                    .check(&user, operation, &collection, &record, set.as_ref())
                    .map(TxReply::Allowed)
                    .map_err(|cause| DbError::from(&cause))
            })
            .await
        }
        TxRequest::Sql { text, params, scope } => {
            // A raw write has the claim of the request, as a record write has (a read-only statement runs on a reader).
            let origin = write_origin(outside, actor);
            let claim = AbandonOnDrop(outside.claim.clone());
            let held = claim.0.clone();
            #[cfg(feature = "test-support")]
            let pool = outside.pool.clone();
            let rows = blocking(move || {
                #[cfg(feature = "test-support")]
                pool.note_for_tests("outside:sql");
                database.sql_unless_gone_with_seq(origin, (&text, &params), held, scope)
            })
            .await;
            drop(claim);
            // A statement that changed no row made no commit and has no sequence.
            rows.map(|(seq, rows)| {
                if let Some(seq) = seq {
                    outside.note_commit(seq);
                }
                TxReply::SqlRows(rows)
            })
        }
        // Served by `serve_parsed` with `outside_write`: this arm is a defect of the caller, and it answers with an error.
        TxRequest::Write { .. } => Err(invalid("db", "a record write was not served by outside_write")),
        TxRequest::Enqueue(job) => {
            // Its own small write transaction, with the claim of the request (spec 8.9; plan 2, Task 2): a job of a call
            // that ended before the writer reached it is not stored.
            let origin = outside.origin.clone();
            let claim = AbandonOnDrop(outside.claim.clone());
            let held = claim.0.clone();
            #[cfg(feature = "test-support")]
            let pool = outside.pool.clone();
            let enqueued = blocking(move || {
                #[cfg(feature = "test-support")]
                pool.note_for_tests("outside:enqueue");
                database.enqueue_job(&origin, job, Some(held)).map(TxReply::Enqueued)
            })
            .await;
            drop(claim);
            enqueued
        }
        TxRequest::Kv(op) => {
            // A read is on a reader connection; a write is its own small write transaction, with the claim of the request,
            // as an enqueue is (ruling 20).
            let claim = AbandonOnDrop(outside.claim.clone());
            let held = claim.0.clone();
            #[cfg(feature = "test-support")]
            let pool = outside.pool.clone();
            let answered = blocking(move || {
                #[cfg(feature = "test-support")]
                pool.note_for_tests("outside:kv");
                database.kv(op, Some(held)).map(TxReply::Kv)
            })
            .await;
            drop(claim);
            answered
        }
        // `parse` makes none of these: a `yjs` request outside a transaction goes to the service (`yjs::serve`).
        TxRequest::YjsAppend(_) | TxRequest::YjsLoad { .. } | TxRequest::YjsVersion(_) | TxRequest::YjsVersionState { .. } => {
            Err(unavailable("yjs", "this request works only in a transaction"))
        }
        TxRequest::AuditEvent(event) => {
            // A commit of its own, with the claim of the request, as a record write has. In a job run it has the key of
            // its order number, as a record write has (`serve_parsed`): a run again gets the stored number and writes
            // nothing. A run again with another write at that place diverges (spec 11.4): the event goes out again as a
            // new write that replaces that key. An event in `db.transaction` has the key of the transaction.
            let origin = write_origin(outside, actor);
            let claim = AbandonOnDrop(outside.claim.clone());
            let held = claim.0.clone();
            let run = outside.job.clone();
            // The stored answer is read before the writer, as `before_session` does for a record write: the claim
            // begins once, so a divergence must be known before the first send.
            let written = blocking(move || {
                let events = vec![event];
                // For its marks only: an event has no id.
                RunIds::read(&database, run.as_ref(), key.as_ref())?;
                let key = match key {
                    // After a divergence the key is not read: the write replaces what it holds.
                    Some(key @ JobWriteKey::Replace { .. }) => Some(key.replacing_events(&events)),
                    Some(key) => match database.stored_job_events(&key, &events).map_err(|cause| DbError::from(&cause))? {
                        Some(Err(refusal)) if run.as_ref().is_some_and(|run| run.diverges(&key, &DbError::from(&refusal))) => {
                            Some(key.replacing_events(&events))
                        }
                        _ => Some(key),
                    },
                    None => None,
                };
                let key = match &run {
                    Some(run) => key.map(|key| run.cut(key)),
                    None => key,
                };
                match key {
                    Some(key) => database.write_job_events(origin, events, &key, held),
                    None => database.write_events(origin, events, Some(held)),
                }
                .map_err(|cause| DbError::from(&cause))
            })
            .await;
            drop(claim);
            // `serve_outside` records the number of the commit for a call of `rpc.define`.
            written.map(TxReply::Committed)
        }
        TxRequest::Commit { .. } | TxRequest::Rollback => Err(error("transaction_closed", "the transaction has ended")),
        // `parse` makes these only as `Request::Seed`, which `serve_parsed` serves on the handle of a seed's transaction.
        TxRequest::SeedOwned { .. } | TxRequest::SeedMark { .. } => {
            Err(unavailable("db", "the seed requests work only in the transaction of ctx.put"))
        }
        // As the seed requests: `parse` makes it only as `Request::BuildDone`.
        TxRequest::BuildDone { .. } => Err(unavailable("db", ONLY_A_BUILD_HOOK)),
        // As the seed requests: `parse` makes none; `serve_parsed` sends them on the handle of a job's transaction.
        TxRequest::JobBegin { .. } | TxRequest::JobCheck { .. } | TxRequest::JobWrite { .. } => {
            Err(unavailable("db", "the requests of a job transaction work only in that transaction"))
        }
    };
    answer.unwrap_or_else(TxReply::Failed)
}

/// A record write of a call: who writes, where it comes from, its ops, and the key of a write of a job run.
struct Target {
    authority: Authority,
    origin: Origin,
    ops: Vec<Op>,
    /// True when the answer has the stored records (`TxRequest::Write::records`).
    records: bool,
    key: Option<JobWriteKey>,
    /// The job run of the call, for a write with a key.
    run: Option<JobRun>,
    /// The places of the create ops whose id the server made.
    generated: Vec<usize>,
}

/// The one create-as-update rule of a job run (spec 11.4; the ruling of 2026-12-10), for a record write after a
/// divergence and for a write of a transaction of a run again: the places of the create ops whose row exists and a
/// stored create of this job in the same collection made (an earlier run of the job made it), whoever made the id (the
/// run or the app). Each becomes an update of that row with the values of the create (`Op::create_as_update`), and the
/// `warn` event `job_create_as_update` says so. The update rule of the authority of the write applies. Each other
/// create keeps its id and stays a create.
///
/// # Errors
///
/// The read of a row failed.
fn run_rows(database: &Database, run: &JobRun, ops: &[Op]) -> Result<Vec<usize>, DbError> {
    let mut places = Vec::new();
    for (place, op) in ops.iter().enumerate() {
        let Op::Insert { collection, row } = op else { continue };
        let Some(RowValue::Text(id)) = row.get("id") else { continue };
        // Only a row that a run of this job made (a stored create of the job in this collection made its id) is
        // updated: a row with the same id that another writer made is not the run's, and the create fails as a create
        // (review 4, item 1; review 5, items 3 and 4).
        if !database.job_answers_hold(&run.id, collection, id).map_err(|cause| DbError::from(&cause))? {
            continue;
        }
        let id = RowId::from(id.clone());
        // The run reads its own row, whatever the authority of the write: only the update below is checked by rules.
        if database.get_record(&Authority::Full, collection, &id).map_err(|cause| DbError::from(&cause))?.is_none() {
            continue;
        }
        tracing::warn!(
            job_id = %run.id,
            collection = %collection,
            place,
            "job_create_as_update: a create of a run again has an id whose row an earlier run made; it updates that row"
        );
        places.push(place);
    }
    Ok(places)
}

/// A request of server code on the open transaction of a job run: its creates take the ids of the place (`ids`), and in
/// a run again or after a divergence, a write with creates that `run_rows` finds goes as a `JobWrite`. Each other
/// request goes as it is.
async fn job_write(
    outside: &Outside,
    again: bool,
    mut request: TxRequest,
    generated: Vec<usize>,
    mut ids: RunIds,
) -> Result<(TxRequest, RunIds), DbError> {
    let Some(run) = outside.job.clone() else { return Ok((request, ids)) };
    if !matches!(&request, TxRequest::Write { ops, .. } if ops.iter().any(|op| matches!(op, Op::Insert { .. }))) {
        return Ok((request, ids));
    }
    let database = outside.database.clone();
    blocking(move || {
        let TxRequest::Write { ops, .. } = &mut request else { return Ok((request, ids)) };
        ids.take(&database, ops, &generated)?;
        let as_updates = if again || run.redoes() { run_rows(&database, &run, ops)? } else { Vec::new() };
        let request = if as_updates.is_empty() { request } else { TxRequest::JobWrite { write: Box::new(request), as_updates } };
        Ok((request, ids))
    })
    .await
}

/// The run of the call diverges at the place of `key` (spec 11.4).
fn diverge(outside: &Outside, key: &JobWriteKey) {
    if let Some(run) = &outside.job {
        run.diverges(key, &error("key_reused", "other writes at this place"));
    }
}

/// A record write of a call outside a transaction (spec 8.4): the reads before the session, on the blocking pool; a
/// server session when a hook can run (a wait that holds no thread, spec 7.5); with it and a user, the guards, and then
/// the write, on the blocking pool. When the call gave `claim` up (it ended), nothing is written: before the session,
/// before the write, and in the writer's queue; a call that ends while its write waits for a session drops this future,
/// and its place in the line with it. A write of a job run has a key (plan 2, Task 2B): a key that is stored gives its
/// stored answer with no session and no guard; a refusal of a guard is stored with the key. A key whose order number
/// holds another write is a divergence (spec 11.4): the write goes out as a new write that replaces that key.
async fn write(
    pool: Arc<Pool>,
    database: Arc<Database>,
    target: Target,
    ends: Instant,
    claim: Arc<WriteClaim>,
) -> Result<Written, DbError> {
    let read = (database.clone(), claim.clone());
    let ready = blocking(move || before_session(&read.0, target, &read.1)).await?;
    // A row that the guards read can change before the writer reaches the write: the writer refuses it with
    // `write_conflict`, and the attempt runs again with a new session and the guards on the new state, at most
    // `GUARD_ATTEMPTS` attempts in all (plan dav-4, Task 3d). All attempts share the end and the claim of the call.
    let mut attempt = 1;
    loop {
        let session = if ready.replayed {
            None
        } else {
            pool.server_session(SessionFor::Write(&ready.ops), ends).await.map_err(|_| busy("write"))?
        };
        let (pool, database, claim, ready) = (pool.clone(), database.clone(), claim.clone(), ready.clone());
        match blocking(move || with_session(&pool, &database, ready, session, ends, &claim)).await {
            Err(error) if error.code == "write_conflict" && attempt < GUARD_ATTEMPTS => {
                tracing::debug!(event = "write_conflict", attempt, "a row that a guard read changed; the guards run again");
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// A record write after the reads of `before_session`: its ops (some creates of a run again can be updates now), its
/// key (`None` after a divergence), and whether the key is stored (a replay takes no session).
#[derive(Clone)]
struct Ready {
    authority: Authority,
    origin: Origin,
    ops: Vec<Op>,
    records: bool,
    key: Option<JobWriteKey>,
    replayed: bool,
}

/// The error of a write whose call ended before it ran.
fn ended() -> DbError {
    error("hook_timeout", "the call ended before its write ran")
}

/// The reads of a record write before its server session: the stored answer of its key, and the creates of a run
/// again (see `write`).
fn before_session(database: &Database, target: Target, claim: &Arc<WriteClaim>) -> Result<Ready, DbError> {
    let Target { authority, origin, mut ops, records, key, run, generated } = target;
    if claim.is_gone() {
        return Err(ended());
    }
    // First the ids of the place, so that the hash is of the ops that a run again sends.
    let mut ids = RunIds::read(database, run.as_ref(), key.as_ref())?;
    ids.take(database, &mut ops, &generated)?;
    // A run again: a stored refusal is the answer, and a stored commit goes to the writer with no session and no guard,
    // and the writer gives its stored answer (the records as they were at the commit). Only this run writes the keys of
    // its job, so the writer finds what this read finds.
    // After a divergence the key is not read: the write replaces what it holds.
    let (key, stored) = match key {
        Some(key @ JobWriteKey::Replace { .. }) => (Some(key.replacing_write(&authority, &ops)), None),
        Some(key) => {
            let stored = database.stored_job_answer(&key, &authority, &ops).map_err(|cause| DbError::from(&cause))?;
            (Some(key), stored)
        }
        None => (None, None),
    };
    let (key, replayed) = match (stored, key, &run) {
        // The diverged write replaces the key at its place, with the hash of the ops as the code sent them.
        (Some(Err(refusal)), Some(key), Some(run)) if run.diverges(&key, &DbError::from(&refusal)) => {
            (Some(key.replacing_write(&authority, &ops)), false)
        }
        (Some(Err(refusal)), ..) => return Err(DbError::from(&refusal)),
        (Some(Ok(_)), key, _) => (key, true),
        (None, key, _) => (key, false),
    };
    // After a divergence a create meets the row that an earlier run made with its id: it updates that row, so the run
    // ends with the values of this run and no `conflict` (spec 11.4). A replayed write goes to the writer as sent.
    let updates = match run.as_ref().filter(|run| !replayed && run.redoes()) {
        Some(run) => run_rows(database, run, &ops)?,
        None => Vec::new(),
    };
    // The key of a write that changes so stores the hash of the ops as the code sent them, so a run again replays it.
    let key = if updates.is_empty() { key } else { key.map(|key| key.replacing_write(&authority, &ops)) };
    for place in updates {
        if let Some(op) = ops.get_mut(place) {
            op.create_as_update();
        }
    }
    let key = key.map(|key| key.with_ids(ids.made));
    let key = match &run {
        Some(run) => key.map(|key| run.cut(key)),
        None => key,
    };
    Ok(Ready { authority, origin, ops, records, key, replayed })
}

/// The guards (with a session and a user) and the write of a record write, on the blocking pool (see `write`).
fn with_session(
    pool: &Arc<Pool>,
    database: &Database,
    ready: Ready,
    mut session: Option<Lease>,
    ends: Instant,
    claim: &Arc<WriteClaim>,
) -> Result<Written, DbError> {
    let Ready { authority, origin, ops, records, key, replayed } = ready;
    let authority = &authority;
    // A call that ended runs no guard: a guard after the end could store a keyed refusal (plan dav-4, Task 3d). This
    // also stops a retry after a `write_conflict` whose claim the end gave up.
    if claim.is_gone() {
        return Err(ended());
    }
    // The JS guards (with a session), then the guards of the Rust packages (plan dav-4, Task 3c). A replayed key runs no
    // guard: it gives its stored answer.
    let guards = database.write_guards();
    let mut decided = Decided::default();
    if let Authority::User(user) = authority
        && !replayed
        && (session.is_some() || guards.covers(&ops))
    {
        let read = database
            .guard_read(user, &ops, session.as_ref().map(|lease| lease as &dyn HookSession))
            .map_err(|cause| DbError::from(&cause))?;
        let old = &read.olds;
        // A value above its `maxBytes` is refused first, before a guard gets a copy of it.
        let checked = database.check_max_bytes(&ops).and_then(|()| match session.as_mut() {
            Some(lease) => pool.guard_until(lease, user, &origin, &ops, old, ends),
            None => Ok(()),
        });
        if let Err(refusal) = checked.and_then(|()| read.check_guards(user, &origin, &ops)) {
            // A decided refusal of a guard is the answer of the key (as for a client key, spec 8.4).
            let answer = match &key {
                Some(key) => database.store_job_refusal(key, authority, &ops, &refusal).err().unwrap_or(refusal),
                None => refusal,
            };
            return Err(DbError::from(&answer));
        }
        // The writer checks that the rows that the guards read did not change (plan dav-4, Task 3d).
        decided.read = read.read;
        database.guards_passed();
    }
    if claim.is_gone() {
        // The session ends here, with this function.
        return Err(ended());
    }
    let session = session.map(|lease| -> Box<dyn HookSession> { Box::new(lease) });
    let written = match &key {
        Some(key) => database.write_job_unless_gone(authority, origin, key, ops, session, records, (claim.clone(), decided)),
        None => database.write_unless_gone(authority, origin, ops, session, records, (claim.clone(), decided)),
    };
    written.map_err(|cause| DbError::from(&cause))
}

/// The code of a committed write whose rows are not sent to the call (G121-(2)).
const WRITTEN_NOT_SENT: &str = "written_not_sent";

/// The message of `written_not_sent`. `parseWritten` gives the same text, so the two paths cannot drift.
pub(crate) const WRITTEN_NOT_SENT_MESSAGE: &str =
    "the write is committed, but its record does not fit in the memory of the call: read the row again, or write with { record: false }";

/// The answer to a committed record write outside a transaction: `{"seq":N,"written":[…]}`, written straight from the
/// rows with no `Value` tree, in ASCII only (`AsciiOnly`, ruling R31). The JS half parses it with `parseWritten`,
/// which takes a parse that runs out of memory. An ASCII text is an 8-bit JS string of its own length, and the native
/// reads it with no copy; so a text longer than half the call memory cannot parse in the call (its JS string and its
/// parse each take about its length or more). It is not sent: the answer is the error `written_not_sent` with the seq
/// and no rows (ruling R17). After a divergence of the job run the text has `"diverged":true` (`serve_outside`): it is
/// written here, in the one serialization that the guard measures (ruling R43).
fn written_text(written: &Written, diverged: bool, memory_bytes: usize) -> String {
    #[derive(serde::Serialize)]
    struct Reply<'a> {
        seq: u64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        diverged: bool,
        written: &'a [Row],
    }
    match ascii_json(&Reply { seq: written.seq, diverged, written: &written.records }) {
        Ok(text) if text.len() <= memory_bytes / 2 => text,
        Ok(_) => {
            let mut answer = json!({ "error": {
                "code": WRITTEN_NOT_SENT,
                "message": WRITTEN_NOT_SENT_MESSAGE,
                "field": null,
                "reason": null,
                "seq": written.seq,
            } });
            if diverged {
                answer["diverged"] = Value::Bool(true);
            }
            answer.to_string()
        }
        Err(cause) => error_text(&error("server_error", format!("the answer cannot be sent to server code: {cause}"))),
    }
}

/// The JSON text of `value` in ASCII only (`AsciiOnly`): the form of a write reply (`written_text`). Other answers
/// keep the default form (ruling R44).
///
/// # Errors
///
/// The text of the serialization error of `value`.
fn ascii_json(value: &impl serde::Serialize) -> Result<String, String> {
    let mut text = Vec::new();
    value.serialize(&mut serde_json::Serializer::with_formatter(&mut text, AsciiOnly)).map_err(|cause| cause.to_string())?;
    String::from_utf8(text).map_err(|cause| cause.to_string())
}

/// A compact JSON formatter that writes each character above U+007F as `\uXXXX` (a surrogate pair above U+FFFF).
/// Outside a string JSON has only ASCII, so a raw fragment needs the same escape only inside its strings.
struct AsciiOnly;

impl serde_json::ser::Formatter for AsciiOnly {
    fn write_string_fragment<W: ?Sized + std::io::Write>(&mut self, writer: &mut W, fragment: &str) -> std::io::Result<()> {
        write_ascii(writer, fragment)
    }

    fn write_raw_fragment<W: ?Sized + std::io::Write>(&mut self, writer: &mut W, fragment: &str) -> std::io::Result<()> {
        write_ascii(writer, fragment)
    }
}

/// Writes `fragment` with each character above U+007F as its UTF-16 escapes.
fn write_ascii<W: ?Sized + std::io::Write>(writer: &mut W, fragment: &str) -> std::io::Result<()> {
    let mut start = 0;
    for (place, wide) in fragment.char_indices().filter(|(_, character)| !character.is_ascii()) {
        writer.write_all(&fragment.as_bytes()[start..place])?;
        let mut units = [0u16; 2];
        for unit in wide.encode_utf16(&mut units).iter() {
            write!(writer, "\\u{unit:04x}")?;
        }
        start = place + wide.len_utf8();
    }
    writer.write_all(&fragment.as_bytes()[start..])
}

/// The text of the answer to a request: a JSON object with one key that names the kind of the reply.
pub(crate) fn reply_text(reply: &TxReply) -> String {
    // A page of KV rows is written straight from the rows, with no copy of them in a `Value` tree.
    if let TxReply::Kv(KvAnswer::Keys { rows, more }) = reply {
        return keys_text(rows, *more);
    }
    let value = match reply {
        TxReply::Record(record) => record.as_ref().map_or(Ok(Value::Null), serde_json::to_value).map(|record| json!({ "record": record })),
        TxReply::Records(records) => serde_json::to_value(records).map(|records| json!({ "records": records })),
        TxReply::Groups(snapshot) => snapshot
            .groups
            .iter()
            .map(|group| Ok(json!({ "group": serde_json::to_value(&group.key)?, "values": serde_json::to_value(&group.values)? })))
            .collect::<Result<Vec<Value>, serde_json::Error>>()
            .map(|groups| json!({ "groups": groups })),
        TxReply::Written(records) => serde_json::to_value(records).map(|records| json!({ "written": records })),
        TxReply::Allowed(allowed) => Ok(json!({ "allowed": allowed })),
        TxReply::SqlRows(rows) => Ok(json!({ "rows": rows })),
        TxReply::Done => Ok(json!({ "done": true })),
        TxReply::Committed(seq) => Ok(json!({ "committed": seq })),
        TxReply::Enqueued(id) => Ok(json!({ "enqueued": id })),
        TxReply::Kv(answer) => Ok(kv_answer(answer)),
        TxReply::YjsAppended(appended) => Ok(appended_value(appended)),
        // The server reads a loaded document itself: its state never goes to the JS half as this answer.
        TxReply::YjsLoaded(_) | TxReply::YjsVersionState(_) => Err(serde::ser::Error::custom("a loaded document has no JSON form")),
        // Served by the commit of `serve_parsed`: server code sends no such request.
        TxReply::JobChecked(_) => Ok(error_value(&error("server_error", "the check of a job transaction was not served"))),
        TxReply::Failed(refusal) => Ok(error_value(refusal)),
    };
    value
        .unwrap_or_else(|cause| error_value(&error("server_error", format!("the answer cannot be sent to server code: {cause}"))))
        .to_string()
}

/// The JSON of the outcome of one Yjs batch: the new document sequence, or the code of its refusal (with the document
/// sequence for `stale_revision`).
fn appended_value(appended: &ferrobase_data::Appended) -> Value {
    let document = appended.document.as_str();
    match appended.outcome {
        Ok(seq) => json!({ "appended": { "document": document, "seq": seq } }),
        Err(ferrobase_data::AppendRefusal::NotAllowed) => json!({ "appended": { "document": document, "refused": "not_allowed" } }),
        Err(ferrobase_data::AppendRefusal::Gone) => json!({ "appended": { "document": document, "refused": "unknown_document" } }),
        Err(ferrobase_data::AppendRefusal::VersionTaken) => json!({ "appended": { "document": document, "refused": "conflict" } }),
        Err(ferrobase_data::AppendRefusal::DatabaseChanged) => json!({ "appended": { "document": document, "refused": "storage" } }),
        Err(ferrobase_data::AppendRefusal::Stale { seq }) => {
            json!({ "appended": { "document": document, "refused": "stale_revision", "seq": seq } })
        }
    }
}

/// The JSON of the answer of a KV operation. A value is JSON text that the data core stored, so it stays text here: the JS
/// half parses it.
fn kv_answer(answer: &KvAnswer) -> Value {
    match answer {
        KvAnswer::Value(value) => json!({ "value": value }),
        KvAnswer::Set(done) => json!({ "set": done }),
        KvAnswer::Deleted(done) => json!({ "deleted": done }),
        KvAnswer::Keys { rows, more } => json!({ "keys": rows, "more": more }),
        KvAnswer::Limit { allowed, remaining, retry_after_ms } => {
            json!({ "limit": { "allowed": allowed, "remaining": remaining, "retryAfterMs": retry_after_ms } })
        }
    }
}

/// The answer text of a page of KV rows: `{"keys":[[key,value],…],"more":bool}`; each value is JSON text, so it is a string here.
fn keys_text(rows: &[(String, String)], more: bool) -> String {
    let mut text = String::from("{\"keys\":[");
    for (place, (key, value)) in rows.iter().enumerate() {
        if place > 0 {
            text.push(',');
        }
        text.push('[');
        for (part, item) in [key, value].into_iter().enumerate() {
            if part > 0 {
                text.push(',');
            }
            match serde_json::to_string(item) {
                Ok(item) => text.push_str(&item),
                Err(cause) => return error_text(&error("server_error", format!("the answer cannot be sent to server code: {cause}"))),
            }
        }
        text.push(']');
    }
    text.push_str(if more { "],\"more\":true}" } else { "],\"more\":false}" });
    text
}

/// The answer text of a refusal.
pub(crate) fn error_text(refusal: &DbError) -> String {
    error_value(refusal).to_string()
}

fn error_value(refusal: &DbError) -> Value {
    Value::Object(error_map(refusal))
}

fn error_map(refusal: &DbError) -> Map<String, Value> {
    let error = json!({ "code": refusal.code, "message": refusal.message, "field": refusal.field, "reason": refusal.reason });
    Map::from_iter([("error".to_string(), error)])
}

/// The attached database of `pool`, or the refusal of a call of a pool with none.
pub(crate) fn attached(pool: &Pool) -> Result<Arc<Database>, String> {
    pool.database().ok_or_else(|| error_text(&unavailable("db", "the database is not attached to the pool")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ruling R31: the write reply is ASCII only, each wide character as `\uXXXX` (a pair above U+FFFF), in a text
    /// value, in a json value and in a key; a parse gives the same rows. After a divergence (ruling R43) the same text
    /// has `diverged`, and the guard text has it too.
    #[test]
    fn the_write_reply_is_ascii_and_parses_to_the_same_rows() {
        let text = "é € 😀 \" \\ \n";
        let mut record = Row::new();
        record.insert("title".to_string(), RowValue::Text(text.to_string()));
        record.insert("data".to_string(), RowValue::Json(json!({ "ünï": text })));
        let written = Written { seq: 7, records: vec![record] };
        let rows = json!([{ "title": text, "data": { "ünï": text } }]);
        for diverged in [false, true] {
            let reply = written_text(&written, diverged, usize::MAX);
            assert!(reply.is_ascii(), "{reply}");
            assert!(reply.contains(r"\u00e9 \u20ac \ud83d\ude00"), "{reply}");
            let parsed: Value = serde_json::from_str(&reply).unwrap();
            let mut expected = json!({ "seq": 7, "written": rows });
            if diverged {
                expected["diverged"] = Value::Bool(true);
            }
            assert_eq!(parsed, expected);
        }
        let guarded: Value = serde_json::from_str(&written_text(&written, true, 0)).unwrap();
        assert_eq!(
            (&guarded["error"]["code"], &guarded["error"]["seq"], &guarded["diverged"]),
            (&json!(WRITTEN_NOT_SENT), &json!(7), &json!(true))
        );
    }

    /// Ruling R44: an answer of a diverged run that is not a write keeps the default form (raw UTF-8) and gets
    /// `diverged`. A text that is not a JSON object fails closed: an error answer that still says `diverged`.
    #[test]
    fn a_diverged_answer_keeps_its_form_and_fails_closed() {
        let marked = with_diverged(r#"{"records":[{"title":"é"}]}"#.to_string());
        assert!(marked.contains('é'), "{marked}");
        let parsed: Value = serde_json::from_str(&marked).unwrap();
        assert_eq!(parsed, json!({ "records": [{ "title": "é" }], "diverged": true }));
        let failed: Value = serde_json::from_str(&with_diverged("not json".to_string())).unwrap();
        assert_eq!((&failed["error"]["code"], &failed["diverged"]), (&json!("server_error"), &json!(true)));
    }

    /// The refusal code of `hook_request` for a raw SQL request of `view` in a hook of a package with no grant.
    fn hook_code(view: &str) -> String {
        let package = PackageName::parse("crm").unwrap();
        let access = Arc::new(PackageAccess::new(Default::default()));
        let grants = PackageGrants::default();
        let request = json!({ "view": view, "op": "sql", "text": "SELECT 1", "name": "db.sql" }).to_string();
        let refusal = hook_request(&CallScope::Hook, (&request, None), None, (&package, &access, &grants), None).unwrap_err();
        serde_json::from_str::<Value>(&refusal).unwrap()["error"]["code"].as_str().unwrap().to_string()
    }

    /// G115a: the payload of an enqueue is the bytes beside the request, so a `payload` in its JSON is not a request.
    #[test]
    fn an_enqueue_request_with_a_payload_key_is_invalid() {
        let package = PackageName::parse("crm").unwrap();
        let access = Arc::new(PackageAccess::new(Default::default()));
        let grants = PackageGrants::default();
        let request =
            json!({ "view": "ctx", "op": "enqueue", "name": "jobs.enqueue", "job": "j", "delay": 0, "payload": "{}" }).to_string();
        let who = (&package, &access, &grants);
        let refusal = hook_request(&CallScope::Hook, (&request, Some(b"{}")), None, who, None).map(drop).unwrap_err();
        assert_eq!(serde_json::from_str::<Value>(&refusal).unwrap()["error"]["code"], "server_error", "{refusal}");
        assert!(refusal.contains("beside the request"), "{refusal}");
        // With no `payload` in the JSON, the request still needs its bytes, and they are UTF-8.
        let request = json!({ "view": "ctx", "op": "enqueue", "name": "jobs.enqueue", "job": "j", "delay": 0 }).to_string();
        for bytes in [None, Some(&b"\xff"[..])] {
            let refusal = hook_request(&CallScope::Hook, (&request, bytes), None, who, None).map(drop).unwrap_err();
            assert_eq!(serde_json::from_str::<Value>(&refusal).unwrap()["error"]["code"], "server_error", "{bytes:?}: {refusal}");
            assert!(refusal.contains("UTF-8 text beside the request"), "{bytes:?}: {refusal}");
        }
    }

    /// M5 of the final review: in a hook the view match comes before the grant check, so a request of a view that a hook
    /// has not is `unavailable_here` (what it is with the grant), and only a request of `ctx` is `capability_missing`.
    #[test]
    fn a_hook_view_is_refused_before_the_grant_check() {
        assert_eq!(hook_code("route"), "unavailable_here");
        assert_eq!(hook_code("admin"), "unavailable_here");
        assert_eq!(hook_code("ctx"), "capability_missing");
    }

    /// `channels.publish` in a guard, a `before` or `beforeCommit` hook (both are `CallScope::Hook`) and a data step is
    /// `unavailable_here`: the lease cannot hold the message to the commit of the write. The twins: a KV read of the
    /// hook and a `get` of the guard pass.
    #[test]
    fn a_publish_in_a_lease_is_refused() {
        let package = PackageName::parse("notes").unwrap();
        let access = Arc::new(PackageAccess::single(package.clone()));
        let grants = PackageGrants::default();
        let publish =
            json!({ "view": "ctx", "op": "publish", "name": "channels.publish", "as": null, "channel": "notes.room", "data": "{}" })
                .to_string();
        let guard = CallScope::Guard { user: User::server(ferrobase_data::UserId::from("u"), "member".to_string()) };
        for scope in &[CallScope::Hook, guard, CallScope::DataStep] {
            let Err(refusal) = hook_request(scope, (&publish, None), None, (&package, &access, &grants), None) else {
                panic!("a publish in a lease must be refused")
            };
            assert_eq!(serde_json::from_str::<Value>(&refusal).unwrap()["error"]["code"], "unavailable_here", "{refusal}");
            assert!(refusal.contains("beforeCommit"), "{refusal}");
        }
        let read = json!({ "view": "ctx", "op": "kv", "name": "kv.get", "as": null, "kind": "get", "key": "a" }).to_string();
        assert!(hook_request(&CallScope::Hook, (&read, None), None, (&package, &access, &grants), None).is_ok());
        let get = json!({ "view": "ctx", "op": "get", "name": "db.get", "as": null, "collection": "notes/notes", "id": "a" }).to_string();
        let guard = CallScope::Guard { user: User::server(ferrobase_data::UserId::from("u"), "member".to_string()) };
        assert!(hook_request(&guard, (&get, None), None, (&package, &access, &grants), None).is_ok());
    }

    /// R5 of G118: `records` is a required boolean of a `write` message, so that a write with no flag fails closed and is
    /// never served with a default.
    #[test]
    fn a_write_message_with_no_records_flag_is_refused() {
        let package = PackageName::parse("notes").unwrap();
        let access = Arc::new(PackageAccess::single(package.clone()));
        let grants = PackageGrants::default();
        let ops = json!([{ "update": "notes/notes", "id": "a", "set": { "title": "t" } }]);
        let write = |records: Option<Value>| {
            let mut message = json!({ "view": "ctx", "op": "write", "name": "db.batch", "as": null, "ops": ops });
            if let Some(records) = records {
                message["records"] = records;
            }
            hook_request(&CallScope::Hook, (&message.to_string(), None), None, (&package, &access, &grants), None)
        };
        for records in [None, Some(Value::Null), Some(json!("false")), Some(json!(0))] {
            let Err(refusal) = write(records.clone()) else { panic!("a write with records {records:?} must be refused") };
            let refusal: Value = serde_json::from_str(&refusal).unwrap();
            assert_eq!(refusal["error"]["code"], "server_error", "{refusal}");
            assert!(refusal["error"]["message"].as_str().unwrap().contains("a write has a boolean records"), "{refusal}");
        }
        for records in [false, true] {
            match write(Some(Value::Bool(records))) {
                Ok(TxRequest::Write { records: parsed, .. }) => assert_eq!(parsed, records),
                other => panic!("a write with records {records} must parse: {other:?}"),
            }
        }
    }

    /// R44 of g118: the answer of a run that diverged keeps `diverged: true`. An answer whose text the guard refuses (a
    /// stored row with a token key of serde_json) fails closed as `server_error`, with the flag; the twin keeps its fields.
    #[test]
    fn a_diverged_answer_keeps_its_flag() {
        let plain = serde_json::from_str::<Value>(&with_diverged(json!({ "record": { "a": 1 } }).to_string())).unwrap();
        assert_eq!(plain, json!({ "record": { "a": 1 }, "diverged": true }));
        for marker in ["$serde_json::private::RawValue", "$serde_json::private::Number"] {
            let stored = json!({ "record": { "data": { marker: "{\"a\": 1}" } } }).to_string();
            let answer = serde_json::from_str::<Value>(&with_diverged(stored)).unwrap();
            assert_eq!(answer["diverged"], true, "{marker}: {answer}");
            assert_eq!(answer["error"]["code"], "server_error", "{marker}: {answer}");
            assert!(answer.get("record").is_none(), "{marker}: {answer}");
        }
    }
}
