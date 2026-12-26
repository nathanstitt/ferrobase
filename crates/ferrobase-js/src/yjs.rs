//! The `yjs` functions of `ferrobase:server` (spec 2d section 15): the service that the binary gives the pool
//! ([`AppYjs`]) and the requests of the JS half.
//!
//! Each request is a request of the database primitive whose `op` starts with `yjs.`, with its update as bytes. Outside
//! a transaction it goes to [`AppYjs`]. In `db.transaction`, `apply`, `restore` and `createVersion` join the
//! transaction: the stored parts come from the transaction ([`TxRequest::YjsLoad`]) and the batch goes to it
//! ([`TxRequest::YjsAppend`]).

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use ferrobase_data::{
    CollectionName, DbError, NewVersion, PackageName, RowId, TxHandle, TxReply, TxRequest, User, UserId, WriteClaim,
    yjs::{AppendBatch, AppendRefusal, BatchSource, DocTarget, DocumentId, Loaded, VersionKind, VersionRow, VersionWrite, YjsTrigger},
};
use serde_json::{Map, Value, json};

use crate::primitives::{CallScope, Outside, blocking, error, invalid, on_handle_claimed, recheck_caller, unavailable};
use crate::route_call::{RouteScopes, ScopeNeed};
use crate::tokens::{self, SignRequest, TokenKey};

/// The purpose of a share token (plan 2d-3 ruling 17).
const SHARE_PURPOSE: &str = "yjs.share";
/// The shortest and the longest life of a share token: 1 s and 30 days.
const SHARE_TTL_MS: std::ops::RangeInclusive<i64> = 1_000..=30 * 24 * 60 * 60 * 1_000;

/// Who calls: a user (the row rules of that user hold) or full authority (a job, a hook, `ctx.admin.db`, a registry
/// entry).
#[derive(Debug, Clone)]
pub enum YjsCaller {
    /// The caller of a route or of an RPC function.
    User(User),
    /// No user rules.
    Full,
}

/// The appends that one run of a `yjs.onAppend` job made to its own document (spec 15.3: they do not trigger it again).
/// The run keeps them in memory and marks them only when it ends with no error, so a run that fails marks nothing.
#[derive(Debug)]
pub struct TriggerRun {
    target: DocTarget,
    marks: Mutex<Marks>,
}

#[derive(Debug, Clone, Copy)]
struct Marks {
    /// The sequence up to which the run covers the document: the `seq` of its payload, then each append of its own that
    /// follows with no gap. An append of another source makes a gap, so a later run gets it.
    covered: u64,
    /// `covered` with the appends of the open transaction.
    pending: u64,
}

impl PartialEq for TriggerRun {
    fn eq(&self, other: &TriggerRun) -> bool {
        std::ptr::eq(self, other)
    }
}

impl TriggerRun {
    /// The run of the job with `payload`, `{ target, seq, fromSeq }`; `None` when it is not one.
    pub fn of_payload(payload: &str) -> Option<TriggerRun> {
        let payload: Value = ferrobase_json::from_str(payload).ok()?;
        let target = payload.get("target")?;
        let text = |key: &str| target.get(key).and_then(Value::as_str);
        let target = DocTarget {
            collection: CollectionName::parse(text("collection")?).ok()?,
            record: RowId::from(text("id")?),
            field: text("field")?.to_string(),
        };
        let seq = payload.get("seq")?.as_u64()?;
        Some(TriggerRun { target, marks: Mutex::new(Marks { covered: seq, pending: seq }) })
    }

    fn marks(&self) -> std::sync::MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The document of the run.
    pub(crate) fn target(&self) -> &DocTarget {
        &self.target
    }

    /// The sequence that the run covers.
    pub(crate) fn covered(&self) -> u64 {
        self.marks().covered
    }

    /// The run covers the sequences up to `seq` from its start: those of the earlier attempts of its job.
    pub(crate) fn cover(&self, seq: u64) {
        let mut marks = self.marks();
        marks.covered = marks.covered.max(seq);
        marks.pending = marks.covered;
    }

    /// An append of the run to `target` committed with the document sequence `seq`.
    pub fn appended(&self, target: &DocTarget, seq: u64) {
        let mut marks = self.marks();
        if *target == self.target && seq == marks.covered + 1 {
            marks.covered = seq;
        }
    }

    /// A transaction of the run begins.
    pub(crate) fn begun(&self) {
        let mut marks = self.marks();
        marks.pending = marks.covered;
    }

    /// The open transaction of the run appended to `target` with the document sequence `seq`.
    fn appended_in_tx(&self, target: &DocTarget, seq: u64) {
        let mut marks = self.marks();
        if *target == self.target && seq == marks.pending + 1 {
            marks.pending = seq;
        }
    }

    /// The open transaction of the run committed.
    pub(crate) fn committed(&self) {
        let mut marks = self.marks();
        marks.covered = marks.covered.max(marks.pending);
    }
}

/// One run of a trigger that the host registered (a Rust package), and not server code.
pub struct NativeTriggerRun {
    /// The document.
    pub target: DocTarget,
    /// The document sequence at the enqueue.
    pub seq: u64,
    /// The document sequence that the runs before this one handled.
    pub from_seq: u64,
    /// The record of the appends of the run.
    pub run: Arc<TriggerRun>,
    /// The call limit (`serverCode.callLimitMs`).
    pub limit: Duration,
}

/// The failure of a [`NativeTrigger`].
#[derive(Debug)]
pub struct NativeTriggerFailure {
    /// The code; `read_only` counts no attempt when the run met the read-only mode.
    pub code: &'static str,
    /// What failed.
    pub message: String,
    /// True when no later attempt can pass: the job fails at once.
    pub permanent: bool,
    /// True when this process cannot run the handler at all (a seed run): the job waits again and the run counts no
    /// attempt, so the runner never fails it here.
    pub uncounted: bool,
}

/// The function of a trigger that the host registered.
pub type NativeTrigger = Box<dyn FnOnce(NativeTriggerRun) -> Pin<Box<dyn Future<Output = Result<(), NativeTriggerFailure>> + Send>> + Send>;

/// The future of a call of [`AppYjs`].
pub type YjsFuture<T> = Pin<Box<dyn Future<Output = Result<T, YjsCallError>> + Send>>;

/// The result of a restore on a copy of a document.
#[derive(Debug)]
pub struct RestoreCopy {
    /// The update that restores the version.
    pub update: Vec<u8>,
    /// The full state before the restore, for the `before_restore` version.
    pub current: Vec<u8>,
    /// The database id that the update was built with.
    pub database_id: u64,
}

/// The service that server code reaches. The binary implements it over the hub's rooms. With a [`YjsCaller::User`] each
/// call checks the row rules of that user: the read rule for `state` and `versions`, the update rule for the others.
pub trait AppYjs: Send + Sync {
    /// The committed full state and its document sequence; with `seq`, the state at that sequence.
    fn state(&self, caller: YjsCaller, target: DocTarget, seq: Option<u64>) -> YjsFuture<(Bytes, u64)>;
    /// Appends `update` through the room of the document, in slices when it is large. `version` is the label of a
    /// `before_apply` version. The answer is the new document sequence. `run` records each committed slice.
    fn apply(
        &self,
        caller: YjsCaller,
        target: DocTarget,
        update: Bytes,
        expect_seq: Option<u64>,
        version: Option<String>,
        run: Option<Arc<TriggerRun>>,
    ) -> YjsFuture<u64>;
    /// The triggers that the host registered for packages that started.
    fn native_triggers(&self) -> Vec<YjsTrigger>;
    /// The function of the job `name` of `package` when the host registered it, also for a package that did not start
    /// yet.
    fn native_trigger(&self, package: &str, name: &str) -> Option<NativeTrigger>;
    /// The job of the trigger of `document` ended: appends during it can make one more job.
    fn trigger_ran(&self, document: DocumentId);
    /// The sequence that the runs of the job of the trigger of `document` saw or made in this process; 0 with no run.
    fn trigger_tried(&self, document: &DocumentId) -> u64;
    /// The number of the server code now; a run reads it at its start.
    fn trigger_epoch(&self) -> u64;
    /// Sets that sequence after a run that started at `epoch`; a later epoch drops it. Call it before the end of the job
    /// row.
    fn set_trigger_tried(&self, document: &DocumentId, seq: u64, epoch: u64);
    /// Writes a version of the committed state; the answer is its id and its sequence.
    fn create_version(&self, caller: YjsCaller, target: DocTarget, label: Option<String>, kind: VersionKind) -> YjsFuture<(String, u64)>;
    /// The versions of the document.
    fn versions(&self, caller: YjsCaller, target: DocTarget) -> YjsFuture<Vec<VersionRow>>;
    /// Deletes a version; false when the document has none with the id.
    fn delete_version(&self, caller: YjsCaller, target: DocTarget, id: String) -> YjsFuture<bool>;
    /// Restores a version as new edits; the answer is the new document sequence. `run` records it.
    fn restore(
        &self,
        caller: YjsCaller,
        target: DocTarget,
        version: String,
        expect_seq: Option<u64>,
        run: Option<Arc<TriggerRun>>,
    ) -> YjsFuture<u64>;
    /// The document of a share token: `not_found` when the share row is not there, `unknown_document` when the document
    /// is not. A user must have the right that the token gives (the update rule when `edit`, else the read rule), or
    /// `not_allowed`.
    fn share_target(&self, caller: YjsCaller, target: DocTarget, share: (CollectionName, RowId), edit: bool) -> YjsFuture<DocumentId>;
    /// The largest update that one batch holds.
    fn slice_bytes(&self) -> usize;
    /// A new version id.
    fn new_version_id(&self) -> String;
    /// `invalid_update` when `update` is no Update V1 within the read limits.
    ///
    /// # Errors
    /// As said.
    fn scan(&self, update: &[u8]) -> Result<(), YjsCallError>;
    /// Applies `update` to a copy of `loaded` with the server client id: the checks of a server apply, and no pending
    /// content. It writes nothing. It blocks.
    ///
    /// # Errors
    /// `invalid_update`, `document_too_large`, `server_busy` or `storage`.
    fn copy_apply(&self, loaded: &Loaded, update: &[u8]) -> Result<(), YjsCallError>;
    /// The full state of `loaded`. It blocks.
    ///
    /// # Errors
    /// `server_busy` or `storage`.
    fn copy_state(&self, loaded: &Loaded) -> Result<Vec<u8>, YjsCallError>;
    /// The restore of `version_state` over a copy of `loaded`. It writes nothing. It blocks.
    ///
    /// # Errors
    /// `invalid_update`, `server_busy` or `storage`.
    fn copy_restore(&self, loaded: &Loaded, version_state: &[u8]) -> Result<RestoreCopy, YjsCallError>;
}

/// The code of a failed `yjs.*` call or slice (spec 24; ruling 29). `Other` keeps a code that is not in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YjsErrorCode {
    /// `storage`
    Storage,
    /// `server_busy`
    ServerBusy,
    /// `hook_timeout`
    HookTimeout,
    /// `server_error`
    ServerError,
    /// `read_only`
    ReadOnly,
    /// `not_allowed`
    NotAllowed,
    /// `invalid_update`
    InvalidUpdate,
    /// `document_too_large`
    DocumentTooLarge,
    /// `unknown_document`
    UnknownDocument,
    /// A code that is not in the list; it is permanent.
    Other(String),
}

impl YjsErrorCode {
    /// The code text of spec 24.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            YjsErrorCode::Storage => "storage",
            YjsErrorCode::ServerBusy => "server_busy",
            YjsErrorCode::HookTimeout => "hook_timeout",
            YjsErrorCode::ServerError => "server_error",
            YjsErrorCode::ReadOnly => "read_only",
            YjsErrorCode::NotAllowed => "not_allowed",
            YjsErrorCode::InvalidUpdate => "invalid_update",
            YjsErrorCode::DocumentTooLarge => "document_too_large",
            YjsErrorCode::UnknownDocument => "unknown_document",
            YjsErrorCode::Other(code) => code,
        }
    }

    /// True for a failure that can pass later (spec 15.1, the closed list).
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            YjsErrorCode::Storage
                | YjsErrorCode::ServerBusy
                | YjsErrorCode::HookTimeout
                | YjsErrorCode::ServerError
                | YjsErrorCode::ReadOnly
        )
    }
}

/// A failed `yjs.*` call. It holds no content of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YjsCallError {
    /// The call did nothing.
    Refused {
        /// The code of spec 24.
        code: &'static str,
        /// What failed.
        message: &'static str,
        /// The document sequence, for `stale_revision`.
        seq: Option<u64>,
    },
    /// A large `apply` stopped after its first slices (code `partial_apply`).
    PartialApply {
        /// The code of the failed slice.
        cause: YjsErrorCode,
        /// The document sequence after the last committed slice.
        seq: u64,
        /// The committed slices.
        applied: u32,
        /// All slices.
        slices: u32,
    },
}

impl YjsCallError {
    /// A refusal with no document sequence.
    #[must_use]
    pub fn new(code: &'static str, message: &'static str) -> YjsCallError {
        YjsCallError::Refused { code, message, seq: None }
    }

    /// `stale_revision`: the document is at `seq`.
    #[must_use]
    pub fn stale(seq: u64) -> YjsCallError {
        YjsCallError::Refused { code: "stale_revision", message: "the document has another sequence", seq: Some(seq) }
    }

    fn answer(&self) -> Value {
        match self {
            YjsCallError::Refused { code, message, seq } => json!({ "error": { "code": code, "message": message, "seq": seq } }),
            YjsCallError::PartialApply { cause, seq, applied, slices } => json!({ "error": {
                "code": "partial_apply",
                "message": "the apply stopped: the document holds a part of the update",
                "cause": cause.as_str(),
                "seq": seq,
                "applied": applied,
                "slices": slices,
            } }),
        }
    }
}

impl From<DbError> for YjsCallError {
    fn from(failure: DbError) -> YjsCallError {
        let message = match failure.code {
            "not_allowed" => "the caller cannot write the document",
            "unknown_document" => "the row or its document is not there",
            "unavailable_here" => "yjs does not work here",
            "session_ended" => "the session of this request has ended",
            _ => "the request failed",
        };
        YjsCallError::new(failure.code, message)
    }
}

/// The text of a `yjs` request, `None` for another request of the database primitive.
pub(crate) fn request_of(text: &str) -> Option<Map<String, Value>> {
    if !text.contains("\"yjs.") {
        return None;
    }
    let message: Map<String, Value> = ferrobase_json::from_str(text).ok()?;
    message.get("op").and_then(Value::as_str).is_some_and(|op| op.starts_with("yjs.")).then_some(message)
}

/// Serves one `yjs` request of a call on a shared thread: the JSON text of the answer, and its bytes (the state).
pub(crate) async fn serve(
    scope: &CallScope,
    outside: &Outside,
    message: Map<String, Value>,
    bytes: Option<Bytes>,
) -> (String, Option<Bytes>) {
    match run(scope, outside, &message, bytes).await {
        Ok((answer, bytes)) => (answer.to_string(), bytes),
        Err(refusal) => (refusal.answer().to_string(), None),
    }
}

/// The parts of one request.
struct Request<'a> {
    message: &'a Map<String, Value>,
    name: &'a str,
}

impl Request<'_> {
    fn broken(&self, key: &str) -> YjsCallError {
        invalid(self.name, key).into()
    }

    fn text(&self, key: &str) -> Result<String, YjsCallError> {
        self.message.get(key).and_then(Value::as_str).map(str::to_string).ok_or_else(|| self.broken(key))
    }

    fn optional_text(&self, key: &str) -> Result<Option<String>, YjsCallError> {
        match self.message.get(key) {
            None | Some(Value::Null) => Ok(None),
            _ => self.text(key).map(Some),
        }
    }

    fn optional_seq(&self, key: &str) -> Result<Option<u64>, YjsCallError> {
        match self.message.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value.as_u64().map(Some).ok_or_else(|| self.broken(key)),
        }
    }

    fn member(&self, object: &Value, key: &str) -> Result<String, YjsCallError> {
        object.get(key).and_then(Value::as_str).map(str::to_string).ok_or_else(|| self.broken(key))
    }

    fn collection(&self, object: &Value) -> Result<CollectionName, YjsCallError> {
        CollectionName::parse(&self.member(object, "collection")?)
            .map_err(|_| YjsCallError::new("unknown_collection", "unknown collection"))
    }

    fn target(&self) -> Result<DocTarget, YjsCallError> {
        let object = self.message.get("target").ok_or_else(|| self.broken("target"))?;
        Ok(DocTarget {
            collection: self.collection(object)?,
            record: RowId::from(self.member(object, "id")?.as_str()),
            field: self.member(object, "field")?,
        })
    }
}

/// True for a request of a route that has full authority: it is in a transaction that is not bound to the caller, which
/// is one of `ctx.admin.db`, and its call may use that view (`admin`).
fn in_admin_transaction(admin: bool, view: &str, scope_unbound: bool) -> bool {
    admin && view == "tx" && scope_unbound
}

/// Who the request acts for. A route or an RPC function acts for its caller; a transaction of `ctx.admin.db` and each
/// other call have full authority. A caller that writes is read again, and its token needs the scope.
async fn caller_of(scope: &CallScope, outside: &Outside, name: &str, view: &str, writes: bool) -> Result<YjsCaller, YjsCallError> {
    let Some(route) = &outside.route else { return Ok(YjsCaller::Full) };
    if in_admin_transaction(route.admin, view, matches!(scope, CallScope::InTransaction { bound: None, .. })) {
        return Ok(YjsCaller::Full);
    }
    match (view, scope) {
        ("tx" | "ctx", _) => {}
        _ => return Err(unavailable(name, "a route calls yjs for its caller, or in a transaction of ctx.admin.db").into()),
    }
    let fresh = if writes { recheck_caller(outside, name).await? } else { None };
    let Some(identity) = fresh.as_ref().or(route.caller.as_ref()) else {
        return Err(unavailable(name, "a public route with no caller calls yjs in a transaction of ctx.admin.db").into());
    };
    let needed = if writes { ScopeNeed::Write } else { ScopeNeed::Read };
    if RouteScopes::lacking(identity.scopes, needed).is_some() {
        return Err(YjsCallError::new("insufficient_scope", "the token of this request has not the scope of this call"));
    }
    Ok(YjsCaller::User(identity.user.clone()))
}

async fn run(
    scope: &CallScope,
    outside: &Outside,
    message: &Map<String, Value>,
    bytes: Option<Bytes>,
) -> Result<(Value, Option<Bytes>), YjsCallError> {
    let name = message.get("name").and_then(Value::as_str).unwrap_or("yjs");
    let request = Request { message, name };
    let op = request.text("op")?;
    let view = request.text("view")?;
    let tx = match scope {
        CallScope::InTransaction { tx, .. } => Some(tx.clone()),
        _ => None,
    };
    if tx.is_some() != (view == "tx") {
        return Err(unavailable(name, "the call holds the single writer: call yjs in the callback of the transaction").into());
    }
    let service = outside.pool.yjs().ok_or_else(|| unavailable(name, "no yjs service is attached to this server"))?;
    let target = request.target()?;
    let writes = !matches!(op.as_str(), "yjs.state" | "yjs.versions");
    let caller = caller_of(scope, outside, name, &view, writes).await?;
    log_other_package(&outside.package, &target);
    let done = |value: Value| Ok((json!({ "ok": value }), None));
    match (op.as_str(), tx) {
        ("yjs.state", _) => {
            let (state, seq) = service.state(caller, target, request.optional_seq("seq")?).await?;
            Ok((json!({ "ok": { "seq": seq } }), Some(state)))
        }
        ("yjs.versions", _) => {
            let versions = service.versions(caller, target).await?;
            done(versions.iter().map(version_value).collect())
        }
        ("yjs.shareToken", _) => done(share_token_of(outside, &*service, &request, caller, target).await?),
        ("yjs.apply", None) => {
            let (expect_seq, label) = (request.optional_seq("expectSeq")?, request.optional_text("version")?);
            let update = bytes.ok_or_else(|| request.broken("update"))?;
            done(json!(service.apply(caller, target, update, expect_seq, label, outside.trigger().cloned()).await?))
        }
        ("yjs.restore", None) => {
            let version = request.text("version")?;
            let expect_seq = request.optional_seq("expectSeq")?;
            done(json!(service.restore(caller, target, version, expect_seq, outside.trigger().cloned()).await?))
        }
        ("yjs.createVersion", None) => {
            let kind = version_kind(&request)?;
            let (id, seq) = service.create_version(caller, target, request.optional_text("label")?, kind).await?;
            done(json!({ "id": id, "seq": seq }))
        }
        ("yjs.deleteVersion", None) => done(json!(service.delete_version(caller, target, request.text("version")?).await?)),
        ("yjs.apply", Some(tx)) => {
            let (expect_seq, label) = (request.optional_seq("expectSeq")?, request.optional_text("version")?);
            let update = bytes.ok_or_else(|| request.broken("update"))?;
            // The size first: a large update is not read.
            if update.len() > service.slice_bytes() {
                return Err(YjsCallError::new("update_too_large", "an update in a transaction is at most one slice"));
            }
            service.scan(&update)?;
            let loaded = load(&tx, &caller, target.clone()).await?;
            expect(&loaded, expect_seq)?;
            let batch = copy_of(service.clone(), loaded, move |service, loaded| {
                service.copy_apply(loaded, &update)?;
                let version = match label {
                    Some(label) => Some(VersionWrite {
                        id: service.new_version_id(),
                        state: service.copy_state(loaded)?,
                        kind: VersionKind::BeforeApply,
                        label: Some(label),
                    }),
                    None => None,
                };
                Ok(Batch { data: update.to_vec(), version, database_id: None, document: loaded.document.clone() })
            })
            .await?;
            done(json!(append_recorded(outside, &tx, &caller, &target, batch).await?))
        }
        ("yjs.restore", Some(tx)) => {
            let (version, expect_seq) = (request.text("version")?, request.optional_seq("expectSeq")?);
            // The load checks the update rule; the version is read in the transaction, which can have made it.
            let loaded = load(&tx, &caller, target.clone()).await?;
            let read = TxRequest::YjsVersionState { document: loaded.document.clone(), id: version };
            let state = match on_handle_claimed(tx.clone(), read, WriteClaim::new()).await {
                TxReply::YjsVersionState(state) => state,
                other => return Err(failure_of(other)),
            };
            expect(&loaded, expect_seq)?;
            let batch = copy_of(service.clone(), loaded, move |service, loaded| {
                let restored = service.copy_restore(loaded, &state)?;
                let version =
                    VersionWrite { id: service.new_version_id(), state: restored.current, kind: VersionKind::BeforeRestore, label: None };
                let (data, database_id) = (restored.update, Some(restored.database_id));
                Ok(Batch { data, version: Some(version), database_id, document: loaded.document.clone() })
            })
            .await?;
            done(json!(append_recorded(outside, &tx, &caller, &target, batch).await?))
        }
        ("yjs.createVersion", Some(tx)) => {
            let (kind, label) = (version_kind(&request)?, request.optional_text("label")?);
            let loaded = load(&tx, &caller, target).await?;
            let seq = loaded.seq;
            let created_by: Option<UserId> = match &caller {
                YjsCaller::User(user) => Some(user.id.clone()),
                YjsCaller::Full => None,
            };
            let (document, id, state) = copy_of(service.clone(), loaded, |service, loaded| {
                Ok((loaded.document.clone(), service.new_version_id(), service.copy_state(loaded)?))
            })
            .await?;
            let created_at = outside.database.clock().now_ms();
            let row = VersionRow { id: id.clone(), seq, kind, label, created_by, created_at };
            match on_handle_claimed(tx, TxRequest::YjsVersion(Box::new(NewVersion { document, row, state })), WriteClaim::new()).await {
                TxReply::Done => done(json!({ "id": id, "seq": seq })),
                other => Err(failure_of(other)),
            }
        }
        ("yjs.deleteVersion", Some(_)) => Err(unavailable(name, "delete a version outside a transaction").into()),
        _ => Err(request.broken("op")),
    }
}

fn version_kind(request: &Request<'_>) -> Result<VersionKind, YjsCallError> {
    match request.optional_text("kind")?.as_deref() {
        None | Some("manual") => Ok(VersionKind::Manual),
        Some("auto") => Ok(VersionKind::Auto),
        Some(_) => Err(request.broken("kind")),
    }
}

fn version_value(version: &VersionRow) -> Value {
    json!({
        "id": version.id,
        "seq": version.seq,
        "kind": version.kind.as_str(),
        "label": version.label,
        "createdBy": version.created_by.as_ref().map(UserId::as_str),
        "createdAt": version.created_at,
    })
}

fn failure_of(reply: TxReply) -> YjsCallError {
    match reply {
        TxReply::Failed(failure) => failure.into(),
        _ => error("server_error", "the transaction gave another answer to a yjs request").into(),
    }
}

async fn load(tx: &Arc<TxHandle>, caller: &YjsCaller, target: DocTarget) -> Result<Loaded, YjsCallError> {
    let user = match caller {
        YjsCaller::User(user) => Some(user.clone()),
        YjsCaller::Full => None,
    };
    match on_handle_claimed(tx.clone(), TxRequest::YjsLoad { target, user }, WriteClaim::new()).await {
        TxReply::YjsLoaded(loaded) => Ok(*loaded),
        other => Err(failure_of(other)),
    }
}

fn expect(loaded: &Loaded, expect_seq: Option<u64>) -> Result<(), YjsCallError> {
    match expect_seq {
        Some(expected) if expected != loaded.seq => Err(YjsCallError::stale(loaded.seq)),
        _ => Ok(()),
    }
}

/// Runs `work` on the copy of a loaded document, on a blocking thread.
async fn copy_of<T: Send + 'static>(
    service: Arc<dyn AppYjs>,
    loaded: Loaded,
    work: impl FnOnce(&dyn AppYjs, &Loaded) -> Result<T, YjsCallError> + Send + 'static,
) -> Result<T, YjsCallError> {
    blocking(move || Ok(work(&*service, &loaded))).await.map_err(YjsCallError::from)?
}

/// The batch of a transaction.
struct Batch {
    data: Vec<u8>,
    version: Option<VersionWrite>,
    database_id: Option<u64>,
    document: DocumentId,
}

/// [`append`], and the run of a trigger records it.
async fn append_recorded(
    outside: &Outside,
    tx: &Arc<TxHandle>,
    caller: &YjsCaller,
    target: &DocTarget,
    batch: Batch,
) -> Result<u64, YjsCallError> {
    let seq = append(tx, caller, batch).await?;
    if let Some(run) = outside.trigger() {
        run.appended_in_tx(target, seq);
    }
    Ok(seq)
}

/// Appends `batch` to the transaction; the answer is the new document sequence.
async fn append(tx: &Arc<TxHandle>, caller: &YjsCaller, batch: Batch) -> Result<u64, YjsCallError> {
    let source = match caller {
        YjsCaller::User(user) => BatchSource::Users(vec![user.clone()]),
        YjsCaller::Full => BatchSource::Server,
    };
    let Batch { data, version, database_id, document } = batch;
    let batch = AppendBatch { document, data, source, expect_seq: None, version, database_id };
    match on_handle_claimed(tx.clone(), TxRequest::YjsAppend(batch), WriteClaim::new()).await {
        TxReply::YjsAppended(appended) => appended.outcome.map_err(|refusal| match refusal {
            AppendRefusal::NotAllowed => YjsCallError::new("not_allowed", "the caller cannot write the document"),
            AppendRefusal::Gone => YjsCallError::new("unknown_document", "the row or its document is not there"),
            AppendRefusal::Stale { seq } => YjsCallError::stale(seq),
            AppendRefusal::VersionTaken => YjsCallError::new("conflict", "a version has this id already"),
            AppendRefusal::DatabaseChanged => YjsCallError::new("storage", "the database changed"),
        }),
        other => Err(failure_of(other)),
    }
}

/// Ruling 66: a package may call across packages; the server says so. The line has the two packages only.
pub fn log_other_package(package: &PackageName, target: &DocTarget) {
    if let Some(owner) = target.collection.package()
        && owner != package
    {
        // No parent span: a caller's span can name a user.
        tracing::info!(
            parent: None,
            package = %package.as_str(),
            owner = %owner.as_str(),
            "a yjs call on a field of another package"
        );
    }
}

/// What a share token is for.
pub struct ShareRequest {
    /// Who asks.
    pub caller: YjsCaller,
    /// The document.
    pub target: DocTarget,
    /// The share row.
    pub share: (CollectionName, RowId),
    /// True for the role `edit`, false for `read`.
    pub edit: bool,
    /// The end of the life of the token.
    pub expires_at_ms: i64,
}

/// A share token (spec 14.5; ruling 53 as amended): a signed token of `package`, for a share row of that package. The
/// document can belong to another package.
///
/// # Errors
/// `invalid_argument`, `not_allowed`, `not_found`, `unknown_document`, or `unavailable_here` with no key.
pub async fn share_token(
    service: &dyn AppYjs,
    key: Option<Arc<dyn TokenKey>>,
    package: &PackageName,
    now_ms: i64,
    request: ShareRequest,
) -> Result<String, YjsCallError> {
    let ShareRequest { caller, target, share: (collection, id), edit, expires_at_ms } = request;
    let ttl_ms = expires_at_ms.saturating_sub(now_ms);
    if !SHARE_TTL_MS.contains(&ttl_ms) {
        return Err(YjsCallError::new("invalid_argument", "expiresAt is 1 second to 30 days from now"));
    }
    if collection.package() != Some(package) {
        return Err(YjsCallError::new("not_allowed", "the share row is of the package that makes the token"));
    }
    let data = json!({
        "c": target.collection.to_string(),
        "i": target.record.as_str(),
        "f": target.field,
        "r": if edit { "edit" } else { "read" },
        "s": [collection.to_string(), id.as_str()],
    })
    .to_string();
    let owner = target.collection.package().map_or("core", PackageName::as_str).to_string();
    service.share_target(caller, target, (collection, id), edit).await?;
    let key = key.ok_or_else(|| YjsCallError::new("unavailable_here", "yjs does not work here"))?;
    let package = package.as_str();
    let sign = SignRequest { purpose: SHARE_PURPOSE, subject: package, data: &data, ttl_ms };
    let token = tokens::sign(key.as_ref(), package, &sign, now_ms)?;
    tracing::info!(parent: None, package, owner = %owner, "a share token was made");
    Ok(token)
}

/// `yjs.shareToken`: [`share_token`] with the parts of the request.
async fn share_token_of(
    outside: &Outside,
    service: &dyn AppYjs,
    request: &Request<'_>,
    caller: YjsCaller,
    target: DocTarget,
) -> Result<Value, YjsCallError> {
    let edit = match request.text("role")?.as_str() {
        "edit" => true,
        "read" => false,
        _ => return Err(YjsCallError::new("invalid_argument", "the role is read or edit")),
    };
    let share = request.message.get("share").ok_or_else(|| request.broken("share"))?;
    let (collection, id) = (request.collection(share)?, RowId::from(request.member(share, "id")?.as_str()));
    // An absent `expiresAt` is a life that is not allowed.
    let expires_at_ms = request.message.get("expiresAt").and_then(Value::as_i64).unwrap_or(i64::MIN);
    let asked = ShareRequest { caller, target, share: (collection, id), edit, expires_at_ms };
    let now_ms = outside.database.clock().now_ms();
    Ok(json!(share_token(service, outside.pool.token_key(), &outside.package, now_ms, asked).await?))
}

#[cfg(test)]
mod tests {
    use super::in_admin_transaction;

    /// Server code cannot make an unbound transaction without the view `admin`, so the decision is tested here.
    #[test]
    fn only_a_call_with_the_admin_view_gets_full_authority_in_a_transaction() {
        assert!(in_admin_transaction(true, "tx", true));
        assert!(!in_admin_transaction(false, "tx", true), "a call with no view admin acts for its caller");
        assert!(!in_admin_transaction(true, "tx", false), "a transaction of ctx.db acts for the caller");
        assert!(!in_admin_transaction(true, "ctx", true));
    }
}
