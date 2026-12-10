//! A lease: one write runtime, held for the session of one transaction (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 8.3 and 8.4). Its hook calls run on the runtime thread of its slot; the lease loops on the events of each
//! call and gives each database request of the hook to the transaction server of the writer.
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Instant;

use ferrobase_data::{
    DbError, HookCall, HookError, HookInput, HookKind, HookReply, HookSession, HookTable, Operation, Row, TxReply, TxRequest, TxServer,
    User, Value as RowValue,
};
use serde_json::{Map, Value, json};

use crate::pool::Shared;
use crate::queue::Kind;
use crate::{CallEnd, CallEvent, CallStart, CallTarget, EventSink, Registrations, RuntimeThread, ThreadGone};

/// One write runtime, held for one transaction: the session of a client batch, or a server session (the write or the
/// transaction of a call on a shared thread). Dropping it frees the runtime, and for a server session one server
/// session of the cap.
///
/// A lease does not keep the pool alive: after the drop of the pool, its calls fail.
pub struct Lease {
    shared: Arc<Shared>,
    slot: usize,
    /// The kind of the session, which its drop gives back to the queue.
    kind: Kind,
    thread: Weak<Mutex<RuntimeThread>>,
    registrations: Arc<Registrations>,
    /// The calls of this lease that wait for their end, the outermost first: a call that a hook makes through a write
    /// is nested in the last one.
    active: Vec<u64>,
    /// True when the thread of the slot ended: the slot becomes dead at the drop.
    gone: bool,
}

impl Lease {
    pub(crate) fn new(
        shared: Arc<Shared>,
        slot: usize,
        kind: Kind,
        thread: Weak<Mutex<RuntimeThread>>,
        registrations: Arc<Registrations>,
    ) -> Lease {
        Lease { shared, slot, kind, thread, registrations, active: Vec::new(), gone: false }
    }

    /// Runs `work` on the thread of the slot. `ThreadGone` when the thread ended or the pool dropped it.
    fn on_thread(&mut self, work: impl FnOnce(&RuntimeThread) -> Result<(), ThreadGone>) -> Result<(), ThreadGone> {
        let result = match self.thread.upgrade() {
            Some(thread) => work(&thread.lock().unwrap_or_else(PoisonError::into_inner)),
            None => Err(ThreadGone),
        };
        if result.is_err() {
            self.gone = true;
        }
        result
    }

    /// Serves one request of a hook: its text as a `TxRequest`, on `tx`; the reply as text.
    fn serve(&mut self, text: &str, tx: &mut dyn TxServer) -> String {
        let reply = match request_of(text) {
            Ok(request) => tx.serve(request, self),
            Err(error) => TxReply::Failed(error),
        };
        reply_text(&reply)
    }

    /// Waits for the end of the call `id`, and serves its requests, until `deadline` on the real clock.
    fn run(&mut self, id: u64, events: &std::sync::mpsc::Receiver<CallEvent>, tx: &mut dyn TxServer, deadline: Instant) -> Waited {
        loop {
            let rest = deadline.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                return Waited::Deadline;
            }
            match events.recv_timeout(rest) {
                Ok(CallEvent::Started) => {}
                Ok(CallEvent::Request { request, text }) => {
                    let reply = self.serve(&text, tx);
                    // A thread that ended disconnects the events too: the next wait sees it.
                    let _ = self.on_thread(|thread| thread.answer(id, request, reply));
                }
                Ok(CallEvent::Ended(end)) => return Waited::Ended(end),
                Err(RecvTimeoutError::Timeout) => return Waited::Deadline,
                Err(RecvTimeoutError::Disconnected) => return Waited::Gone,
            }
        }
    }
}

/// How the wait for a call ended.
enum Waited {
    Ended(CallEnd),
    Deadline,
    Gone,
}

impl HookSession for Lease {
    fn table(&self) -> &HookTable {
        &self.registrations.hooks
    }

    /// Runs one hook on the runtime of the lease. The deadline is on the real clock (the writer gives `Deadline::real`);
    /// the call gets the same instant on the clock of the pool's timer. At the deadline the call is cut, and `call`
    /// returns `HookError::Timeout` with no wait for the JS to stop.
    fn call(&mut self, call: HookCall, tx: &mut dyn TxServer, deadline: Instant) -> Result<HookReply, HookError> {
        if Instant::now() >= deadline {
            return Err(HookError::Timeout);
        }
        let input = input_text(&call).map_err(|error| HookError::Failed(format!("the input of the hook cannot be sent: {error}")))?;
        let id = self.shared.call_id();
        let (sender, events) = std::sync::mpsc::channel();
        let start = CallStart {
            id,
            parent: self.active.last().copied(),
            target: CallTarget::Hook { kind: call.kind, index: call.index },
            input,
            origin: call.origin.clone(),
            deadline: self.shared.timer.now() + deadline.saturating_duration_since(Instant::now()),
            events: EventSink::Std(sender),
        };
        if self.on_thread(|thread| thread.begin(start)).is_err() {
            return Err(HookError::Failed("the runtime thread of the session ended".to_string()));
        }
        self.active.push(id);
        // A panic of the transaction server (the writer catches it: it fails only its batch) must not leave the call
        // waiting in the engine with its runtime: the engine reads no deadline of a call that waits. So an unwind
        // cuts the call, and the lease forgets it, before the panic goes on.
        let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run(id, &events, tx, deadline)));
        self.active.pop();
        let waited = match waited {
            Ok(waited) => waited,
            Err(panic) => {
                let _ = self.on_thread(|thread| thread.cut(id));
                std::panic::resume_unwind(panic);
            }
        };
        match waited {
            Waited::Ended(end) => {
                if matches!(end, CallEnd::Recreated(_)) {
                    self.gone = true;
                }
                result_of(call.kind, call.operation, end)
            }
            Waited::Deadline => {
                let _ = self.on_thread(|thread| thread.cut(id));
                Err(HookError::Timeout)
            }
            Waited::Gone => {
                self.gone = true;
                Err(HookError::Failed("the runtime thread of the session ended".to_string()))
            }
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let gone = self.shared.queue.give_back(self.slot, self.kind, self.gone);
        // The drop of a thread that ended joins it; it is not done under the lock of the queue.
        drop(gone);
    }
}

/// The message of `NoRuntime::call`.
const NO_RUNTIME: &str = "a session with no runtime got a hook call";

/// The session of a transaction that no hook can need (spec section 8.5): the table of the pool, and no runtime.
pub(crate) struct NoRuntime {
    pub(crate) registrations: Arc<Registrations>,
}

impl HookSession for NoRuntime {
    fn table(&self) -> &HookTable {
        &self.registrations.hooks
    }

    /// Never reached: the session is made only for a table with no guard, no `before` hook and no `beforeCommit` hook
    /// (`Pool::no_hooks_session` asserts it), so the writer has no hook to call.
    fn call(&mut self, _call: HookCall, _tx: &mut dyn TxServer, _deadline: Instant) -> Result<HookReply, HookError> {
        Err(HookError::Failed(NO_RUNTIME.to_string()))
    }
}

/// The result of a hook call that ended with `end` (spec sections 9.1 and 9.2).
fn result_of(kind: HookKind, operation: Option<Operation>, end: CallEnd) -> Result<HookReply, HookError> {
    match end {
        CallEnd::Done { result, record } => match kind {
            HookKind::Guard if result != "null" => Err(HookError::Failed("a guard returned a value; it can only reject".to_string())),
            HookKind::Before if result != "null" => {
                Err(HookError::Failed("a before hook must change record in place and return nothing".to_string()))
            }
            HookKind::Before if matches!(operation, Some(Operation::Create | Operation::Update)) => match record {
                Some(text) => parse_row(&text).map(HookReply::Record).map_err(HookError::Failed),
                None => Err(HookError::Failed("the record of a create or update hook is not a JSON object".to_string())),
            },
            HookKind::Guard | HookKind::Before | HookKind::BeforeCommit => Ok(HookReply::Done),
        },
        CallEnd::Thrown { code, reason, field, message, stack } => match (code.as_deref(), reason) {
            (Some("rejected"), Some(reason)) => Err(HookError::Rejected { reason, message, field }),
            (Some("rule_denied"), _) => Err(HookError::Denied),
            _ if stack.is_empty() => Err(HookError::Failed(message)),
            _ => Err(HookError::Failed(format!("{message}\n{stack}"))),
        },
        CallEnd::OutOfMemory => Err(HookError::OutOfMemory),
        CallEnd::Timeout(_) => Err(HookError::Timeout),
        CallEnd::NeverEnds => Err(HookError::Failed("the call awaits a promise that nothing resolves".to_string())),
        CallEnd::Floating(inner) => result_of(kind, operation, *inner),
        CallEnd::LoadFailed(reason) => Err(HookError::Failed(format!("the load of the runtime failed: {reason}"))),
        CallEnd::Recreated(reason) => Err(HookError::Failed(format!("the runtime thread of the session ended: {reason}"))),
    }
}

/// A row from the JSON text of a record. Each value is read as `Value::from_json` reads it; the write path then checks
/// it against its field.
fn parse_row(text: &str) -> Result<Row, String> {
    let fields: Map<String, Value> =
        serde_json::from_str(text).map_err(|error| format!("the record of the hook is not a JSON object: {error}"))?;
    Ok(fields.into_iter().map(|(name, value)| (name, RowValue::from_json(value))).collect())
}

fn user_value(user: &User) -> Value {
    json!({ "id": user.id.as_str(), "role": user.role })
}

fn row_value(row: Option<&Row>) -> Result<Value, serde_json::Error> {
    row.map_or(Ok(Value::Null), serde_json::to_value)
}

/// The context object of a hook call as JSON text (spec sections 9.1 to 9.3; `client/src/server.d.ts`). `db` is added
/// in the runtime.
fn input_text(call: &HookCall) -> Result<String, serde_json::Error> {
    let caller = call.origin.caller.as_ref().map_or(Value::Null, user_value);
    let mut context = Map::new();
    match &call.input {
        HookInput::Guard { user, values, old } => {
            context.insert("user".to_string(), user_value(user));
            if let Some(values) = values {
                context.insert("values".to_string(), serde_json::to_value(values)?);
            }
            if call.operation != Some(Operation::Create) {
                context.insert("old".to_string(), row_value(old.as_ref())?);
            }
        }
        HookInput::Before { record, old } => {
            context.insert("record".to_string(), serde_json::to_value(record)?);
            if call.operation == Some(Operation::Update) {
                context.insert("old".to_string(), row_value(old.as_ref())?);
            }
            context.insert("user".to_string(), caller);
        }
        HookInput::BeforeCommit { changes } => {
            let changes = changes
                .iter()
                .map(|change| -> Result<Value, serde_json::Error> {
                    Ok(json!({
                        "operation": change.operation.as_str(),
                        "id": change.id.as_str(),
                        "record": row_value(change.record.as_ref())?,
                        "old": row_value(change.old.as_ref())?,
                    }))
                })
                .collect::<Result<Vec<Value>, serde_json::Error>>()?;
            context.insert("changes".to_string(), Value::Array(changes));
            context.insert("user".to_string(), caller);
        }
    }
    serde_json::to_string(&Value::Object(context))
}

/// The `TxRequest` of the text of a request. The database primitive of `ferrobase:server` is not in this version, so
/// no request of server code is served: each one gets `unavailable_here`.
#[cfg(not(feature = "test-support"))]
fn request_of(_text: &str) -> Result<TxRequest, DbError> {
    Err(DbError {
        code: "unavailable_here",
        message: "the database primitive of server code is not in this version yet".to_string(),
        field: None,
        reason: None,
    })
}

/// The `TxRequest` of the text of a request of `__test` (feature `test-support`): `wait:find:<collection>` is a `Find`
/// of each record of the collection, `wait:write:<collection>` a `Write` with no op, and each other text (`wait:<name>`,
/// `mark:<name>`) a `Sql` request with the text, which the server of the test reads. The database primitive of
/// `ferrobase:server` comes later; its requests replace these.
#[cfg(feature = "test-support")]
fn request_of(text: &str) -> Result<TxRequest, DbError> {
    use ferrobase_data::{Authority, CollectionName};
    let collection = |name: &str| {
        CollectionName::parse(name).map_err(|error| DbError {
            code: "invalid_request",
            message: format!("the test request names no collection: {error}"),
            field: None,
            reason: None,
        })
    };
    let request = text.strip_prefix("wait:").unwrap_or(text);
    if let Some(name) = request.strip_prefix("find:") {
        return Ok(TxRequest::Find {
            authority: Authority::Full,
            collection: collection(name)?,
            filter: None,
            order: Vec::new(),
            limit: None,
        });
    }
    if let Some(name) = request.strip_prefix("write:") {
        collection(name)?;
        return Ok(TxRequest::Write { authority: Authority::Full, ops: Vec::new() });
    }
    Ok(TxRequest::Sql { text: text.to_string(), params: Vec::new() })
}

fn rows_value(rows: &[Row]) -> Result<Value, serde_json::Error> {
    serde_json::to_value(rows)
}

/// The text of the answer to a request: a JSON object with one key that names the kind of the reply.
fn reply_text(reply: &TxReply) -> String {
    let value = match reply {
        TxReply::Record(record) => row_value(record.as_ref()).map(|record| json!({ "record": record })),
        TxReply::Records(records) => rows_value(records).map(|records| json!({ "records": records })),
        TxReply::Written(records) => rows_value(records).map(|records| json!({ "written": records })),
        TxReply::Allowed(allowed) => Ok(json!({ "allowed": allowed })),
        TxReply::SqlRows(rows) => Ok(json!({ "rows": rows })),
        TxReply::Done => Ok(json!({ "done": true })),
        TxReply::Committed(seq) => Ok(json!({ "committed": seq })),
        TxReply::Failed(error) => Ok(error_value(error)),
    };
    let value = value.unwrap_or_else(|error| {
        error_value(&DbError {
            code: "server_error",
            message: format!("the answer cannot be sent to the hook: {error}"),
            field: None,
            reason: None,
        })
    });
    value.to_string()
}

fn error_value(error: &DbError) -> Value {
    json!({ "error": { "code": error.code, "message": error.message, "field": error.field, "reason": error.reason } })
}
