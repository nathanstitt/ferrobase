//! The write of a client batch under its write key, with the server code, and the error body of a failed write. The
//! socket's `write` message and the HTTP API both call it, so that a write has the same rules on each path.
use ferrobase_data::{
    Authority, CommitMark, Database, Decided, Op, Origin, QueryError, Row, ServerCode, User, WriteError, WriteKey, Written,
};

use crate::protocol::ErrorBody;

/// How [`write_batch`] runs a client batch.
#[derive(Debug, Clone, Copy)]
pub enum WriteMode<'a> {
    /// A real write under its write key: a repeat gets the stored answer, and a refusal of a guard is stored with the
    /// key.
    Keyed(&'a WriteKey),
    /// A dry run (`Database::write_dry_run`): it has no key, so it never reads or writes the key store, and it commits
    /// nothing.
    DryRun,
}

/// The answer of [`write_batch`].
#[derive(Debug, Clone, PartialEq)]
pub enum ClientWritten {
    /// The answer of a real write: the commit's number (the stored number for a repeat).
    Committed(Written),
    /// The answer of a dry run: the record of each insert and update in op order, as the user reads it in the
    /// transaction before its rollback (`None`: the user cannot read it).
    DryRun(Vec<Option<Row>>),
}

/// A client batch under its write key, or its dry run, with the server code (spec section 8.4): the stored answer of a repeat first,
/// then the session (it can wait for a write runtime), then, with a session or a guard of a Rust package that covers an
/// op, the `old` records and the guards (the JS guards first), and last the write with the session. The lock order is a write runtime, then the writer: the session exists before the
/// command goes to the writer. A refusal of a guard that is a decision about the ops is stored with the key.
///
/// `server_busy` (no write runtime in time, or a read of the `old` records that the writer stopped) is not stored. A
/// refusal that is not stored is the answer only when the key still holds no answer (`Database::store_refusal_for`).
///
/// When a row that the guards read changed before the writer reached the write, the writer refuses it with
/// `write_conflict` before its first op and does not store it. The session, the guards and the write then run again on
/// the new state, at most [`ferrobase_data::GUARD_ATTEMPTS`] attempts in all, each with the server code read again; after
/// the last one the answer is `write_conflict`.
///
/// `mark` is the mark of a connection of an impersonation session (1c spec section 21): the commit writes it, so it
/// marks the writes of the batch's hooks too.
///
/// With [`WriteMode::DryRun`] (plan remote-cli-1, ruling 4) there is no key: no stored answer is read, a refusal of a
/// guard is given as it is and not stored, and the batch goes to `Database::write_dry_run` with the same session, mark
/// and generation, which rolls it back after its hooks.
///
/// # Errors
///
/// The refusal or the failure of the write: the stored refusal of a repeat, `server_busy`, a refusal of a guard, or an
/// error of the read before the write or of the write.
pub fn write_batch(
    database: &Database,
    code: &dyn ServerCode,
    (user, mark): (&User, Option<CommitMark>),
    mode: WriteMode<'_>,
    ops: Vec<Op>,
    request_id: String,
) -> Result<ClientWritten, WriteError> {
    let key = match mode {
        WriteMode::Keyed(key) => Some(key),
        WriteMode::DryRun => None,
    };
    // A repeat gets the stored answer, and takes no session and runs no guard and no hook: a full pool never refuses the
    // resend of a committed write (final review of 3a, item 1). A replayed key has no records.
    if let Some(key) = key
        && let Some(answer) = database.stored_answer(user, key, &ops).map_err(read_failure)?
    {
        return answer.map(ClientWritten::Committed);
    }
    // The one place that makes the origin of a client batch: its hooks see the origin `client`.
    let origin = Origin::client(request_id, user.clone());
    // A row that the guards read can change before the writer reaches the write: the writer then refuses it with
    // `write_conflict`, which is not stored, and the guards run again on the new state (plan dav-4, Task 3d).
    ferrobase_data::with_guard_retries(
        |error| matches!(error, WriteError::WriteConflict { .. }),
        |_| attempt(database, code, (user, mark.clone()), (key, &origin), ops.clone()),
    )
}

/// One attempt of [`write_batch`] after the stored answer: the session, the guards and the write.
fn attempt(
    database: &Database,
    code: &dyn ServerCode,
    (user, mark): (&User, Option<CommitMark>),
    (key, origin): (Option<&WriteKey>, &Origin),
    ops: Vec<Op>,
) -> Result<ClientWritten, WriteError> {
    // The server code of this attempt is read one time: its session and its guards are of one generation, and the
    // writer refuses the write when an operation installed another generation before the write reaches it (I1 of the
    // review of Task 12 of plan 4c).
    let pinned = code.pinned();
    let (code, generation): (&dyn ServerCode, Option<u64>) = match &pinned {
        Some((pinned, generation)) => (pinned.as_ref(), Some(*generation)),
        None => (code, None),
    };
    let mut decided = Decided::generation(generation);
    // A twin of the write can commit the key while this one waits for a write runtime.
    let Ok(mut session) = code.session(&ops) else {
        return refused(database, (user, key), &ops, WriteError::Busy);
    };
    // The JS guards (with a session), then the guards of the Rust packages (plan dav-4, Task 3c), before the transaction.
    let guards = database.write_guards();
    if session.is_some() || guards.covers(&ops) {
        // An insert has no `old` record; an update or a delete gets the row after the earlier ops of the batch on it
        // (`None` for a row that the user cannot read, or that an earlier op deleted).
        let read = database.guard_read(user, &ops, session.as_deref()).map_err(read_failure)?;
        // A value above its `maxBytes` is refused first, before a guard gets a copy of it.
        let checked = database.check_max_bytes(&ops).and_then(|()| match session.as_mut() {
            Some(held) => code.guard(held.as_mut(), user, origin, &ops, &read.olds),
            None => Ok(()),
        });
        if let Err(refusal) = checked.and_then(|()| read.check_guards(user, origin, &ops)) {
            drop(session);
            return refused(database, (user, key), &ops, refusal);
        }
        decided.read = read.read;
        database.guards_passed();
    }
    let origin = origin.clone();
    match key {
        Some(key) => database
            .write_keyed_marked_stamped(&Authority::User(user.clone()), origin, Some(key), ops, session, mark, decided)
            .map(ClientWritten::Committed),
        None => database.write_dry_run(user, origin, ops, session, mark, decided).map(ClientWritten::DryRun),
    }
}

/// The answer of a refusal before the writer. A real write stores it with its key (`Database::store_refusal_for`). A
/// dry run has no key: it gives the refusal as it is and stores nothing, so that its refusal never answers a later
/// real write.
fn refused(
    database: &Database,
    (user, key): (&User, Option<&WriteKey>),
    ops: &[Op],
    refusal: WriteError,
) -> Result<ClientWritten, WriteError> {
    match key {
        Some(key) => database.store_refusal_for(user, key, ops, &refusal).map(ClientWritten::Committed),
        None => Err(refusal),
    }
}

/// The message that a client gets for a write that failed on the server (`storage`, `server_error`): a fixed text for
/// each code, so that no SQL text, file path or panic text reaches a client (spec 14.2).
const STORAGE_MESSAGE: &str = "the server could not store this write";
const SERVER_ERROR_MESSAGE: &str = "the server could not do this write";

/// The error body of a failed write for the client. A `storage` or `server_error` failure gets the fixed message of its
/// code, and its detail goes to the log as one `error` event with the code and the request id. The other codes are
/// refusals whose messages are written for the client.
pub fn write_failure_body(failure: &WriteError, request_id: &str) -> ErrorBody {
    let message = match failure {
        WriteError::Storage(detail) => Some((STORAGE_MESSAGE, detail.as_str())),
        WriteError::ServerError(detail) => Some((SERVER_ERROR_MESSAGE, detail.as_str())),
        _ => None,
    };
    let Some((message, detail)) = message else {
        tracing::debug!(code = failure.code(), "refused");
        return ErrorBody::of(failure);
    };
    tracing::error!(code = failure.code(), request_id, detail, "a write failed on the server");
    ErrorBody {
        code: failure.code().to_string(),
        message: message.to_string(),
        field: None,
        reason: failure.reason().map(str::to_string),
        seq: None,
    }
}

/// A failed read before the write: a read that the writer stopped is `server_busy`, which is not stored (spec 8.10); an
/// unknown collection is `unknown_collection`, as the writer gives it.
fn read_failure(error: QueryError) -> WriteError {
    match error {
        QueryError::Stopped => WriteError::Busy,
        // An op of a collection that the schema does not have: the refusal of the writer, not a fault of the store.
        QueryError::UnknownCollection(name) => WriteError::UnknownCollection(name),
        other => WriteError::Storage(other.to_string()),
    }
}
