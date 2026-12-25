//! The record write of the v1 data API (plan remote-cli-1, Task 14; rulings 4-7 and 30): `POST records/write` with the
//! body `{ops, dryRun?}`. The ops are the socket's `WriteOp` JSON, and the write is the socket's
//! `client_write::write_batch`, so a write has the rules, the guards and the hooks of the socket.
//!
//! A real write needs the header `Idempotency-Key` (the form of the socket's write key) and answers `{seq, ids,
//! records?}`. A dry run has no key and answers `{dryRun: true, ids, records}`; it commits nothing and never reads or
//! writes the key store. The `records` of a real write are read after the commit as the user (`get_record`); the raw
//! records of the commit never leave the server.
use axum::http::HeaderMap;
use bytes::Bytes;
use ferrobase_data::{Authority, CollectionName, CommitMark, Op, Row, RowId, User, Value as DataValue, WriteKey};
use ferrobase_sync::client_write::{ClientWritten, WriteMode, write_batch};
use ferrobase_sync::protocol::WriteOp;
use serde::Deserialize;
use serde_json::{Value, json};

use super::ApiBackend;
use super::errors::{ApiError, of_write};
use super::records::Read;

/// The name of the header of the write key.
pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// The body of `records/write`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WriteBody {
    ops: Vec<WriteOp>,
    #[serde(default)]
    dry_run: bool,
}

/// How a checked request writes: under its key, or as a dry run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// A real write under this key.
    Keyed(WriteKey),
    /// A dry run, with no key.
    DryRun,
}

/// A request of `records/write` that is of the form: its mode, its ops and the id of each op.
#[derive(Debug)]
pub struct Prepared {
    /// The mode.
    pub mode: Mode,
    /// The ops, in order.
    pub ops: Vec<Op>,
    /// The id of each op, in op order.
    pub ids: Vec<String>,
}

impl Prepared {
    /// The one collection that each op names, for the log line; `None` for a batch of several collections or of none.
    #[must_use]
    pub fn collection(&self) -> Option<CollectionName> {
        let mut names = self.ops.iter().map(op_collection);
        let first = names.next()?;
        names.all(|name| name == first).then(|| first.clone())
    }
}

/// The collection of `op`.
fn op_collection(op: &Op) -> &CollectionName {
    match op {
        Op::Insert { collection, .. } | Op::Update { collection, .. } | Op::Delete { collection, .. } => collection,
    }
}

/// The id of `op`: of the row of an insert, of the target of an update and a delete.
fn op_id(op: &Op) -> Option<String> {
    match op {
        Op::Insert { row, .. } => match row.get("id") {
            Some(DataValue::Text(id)) => Some(id.clone()),
            _ => None,
        },
        Op::Update { id, .. } | Op::Delete { id, .. } => Some(id.as_str().to_owned()),
    }
}

/// Reads the body and the header of the key (rulings 5 and 6).
///
/// # Errors
///
/// `invalid_request` for a body of another form, a real write with no key or a key of another form, a dry run with a
/// key, and an insert with no text `id`; `unknown_collection` for an address that does not parse, as on the socket.
pub fn prepare(bytes: &Bytes, headers: &HeaderMap) -> Result<Prepared, ApiError> {
    let body: WriteBody =
        ferrobase_json::from_slice(bytes).map_err(|error| ApiError::invalid_request(&format!("the write is not of the form: {error}")))?;
    // Two keys name no one write: the first one must not win in silence (review of Task 14, M3).
    if headers.get_all(IDEMPOTENCY_KEY).iter().nth(1).is_some() {
        return Err(ApiError::invalid_request("a write has one Idempotency-Key header"));
    }
    let key = match headers.get(IDEMPOTENCY_KEY) {
        Some(value) => Some(value.to_str().map_err(|_| ApiError::invalid_request("the Idempotency-Key header is not text"))?),
        None => None,
    };
    let mode = match (body.dry_run, key) {
        (true, Some(_)) => return Err(ApiError::invalid_request("a dry run has no Idempotency-Key")),
        (true, None) => Mode::DryRun,
        (false, None) => return Err(ApiError::invalid_request("a write needs the header Idempotency-Key")),
        (false, Some(text)) => Mode::Keyed(
            WriteKey::parse(text).map_err(|failure| ApiError::invalid_request(&format!("the Idempotency-Key is not valid: {failure}")))?,
        ),
    };
    let ops = body
        .ops
        .into_iter()
        .map(Op::try_from)
        .collect::<Result<Vec<Op>, _>>()
        .map_err(|failure| ApiError::new(404, "unknown_collection", &super::errors::shown_name(&failure.to_string())))?;
    let ids = ops
        .iter()
        .map(|op| op_id(op).ok_or_else(|| ApiError::invalid_request("an insert needs an id")))
        .collect::<Result<Vec<String>, ApiError>>()?;
    Ok(Prepared { mode, ops, ids })
}

/// The write of `prepared` as `user` with `mark`; `reads` is true when the credential has the scope `read` (or is a
/// session), so the answer of a real write has `records`.
///
/// # Errors
///
/// The refusal or the failure of the write, with the status of its code.
pub fn write(backend: &ApiBackend, (user, mark): (&User, Option<CommitMark>), prepared: Prepared, reads: bool, request_id: String) -> Read {
    let Prepared { mode, ops, ids } = prepared;
    let logged_id = request_id.clone();
    // The records of the answer: one for each insert and update, in op order (ruling 7).
    let targets: Vec<(CollectionName, RowId)> = ops
        .iter()
        .filter_map(|op| match op {
            Op::Insert { collection, .. } | Op::Update { collection, .. } => op_id(op).map(|id| (collection.clone(), RowId::from(id))),
            Op::Delete { .. } => None,
        })
        .collect();
    let write_mode = match &mode {
        Mode::Keyed(key) => WriteMode::Keyed(key),
        Mode::DryRun => WriteMode::DryRun,
    };
    let written = write_batch(&backend.database, backend.code.as_ref(), (user, mark), write_mode, ops, request_id);
    match written {
        Ok(ClientWritten::Committed(written)) => {
            let mut answer = json!({"seq": written.seq, "ids": ids});
            // With no `read`, the answer has no `records` key at all (not `null`, which says "the user cannot read
            // it"): a token with only `write` gets no data (ruling 30).
            if reads {
                answer["records"] = Value::Array(read_after(backend, user, &targets, &logged_id));
            }
            Ok(answer)
        }
        Ok(ClientWritten::DryRun(rows)) => {
            let records: Vec<Value> = rows.iter().map(|row| row_json(row.as_ref(), &logged_id)).collect();
            Ok(json!({"dryRun": true, "ids": ids, "records": records}))
        }
        Err(error) => Err(of_write(&error, &logged_id)),
    }
}

/// The record of each target as `user` reads it now, after the commit (`get_record`; ruling 7): the raw records of the
/// commit never leave the server, and a repeat of a key gets the records of now. A row that the user cannot read, or
/// that is gone, is `null`. A failed read is `null` too, and goes to the log: the write is committed, so the answer
/// must still give its number.
fn read_after(backend: &ApiBackend, user: &User, targets: &[(CollectionName, RowId)], request_id: &str) -> Vec<Value> {
    let authority = Authority::User(user.clone());
    targets
        .iter()
        .map(|(collection, id)| match backend.database.get_record(&authority, collection, id) {
            Ok(row) => row_json(row.as_ref(), request_id),
            Err(error) => {
                tracing::error!(target: "ferrobase::data_api", %error, request_id, "the read after a write failed");
                Value::Null
            }
        })
        .collect()
}

/// The JSON of a record as the user reads it; `null` for a row that the user cannot read. A row that does not serialize
/// is `null` too, with an `error` line in the log: a real write is committed then, so its answer must still give its
/// number, and a dry run keeps the same rule so that both answers have one form.
fn row_json(row: Option<&Row>, request_id: &str) -> Value {
    let Some(row) = row else { return Value::Null };
    serde_json::to_value(row).unwrap_or_else(|error| {
        tracing::error!(target: "ferrobase::data_api", %error, request_id, "a record of a write answer did not serialize");
        Value::Null
    })
}
