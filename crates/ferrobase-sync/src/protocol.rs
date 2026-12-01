//! JSON messages of the WebSocket protocol. The TypeScript client is written from the same table.
use ferrobase_data::{CollectionName, Expr, NameError, Op, Row, RowId, UserId};
use serde::{Deserialize, Serialize};

/// A frame from a client. A key that a message does not have makes the frame fail to parse (`invalid_message`):
/// a misspelt key must not pass as a missing one.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", deny_unknown_fields)]
pub enum ClientMessage {
    /// The first message: who the user is. The server answers with `ready`.
    #[serde(rename_all = "camelCase")]
    Hello {
        /// The user id. The thin slice trusts it.
        user_id: UserId,
    },
    /// Starts a subscription. The server answers with a `snapshot`, then sends its changes.
    Sub {
        /// The client's id for the subscription.
        id: String,
        /// The collection's address, such as `notes/notes`. It is parsed by the server, so that an
        /// address that does not parse gets `unknown_collection`, not `invalid_message`.
        collection: String,
        /// A filter on the rows, or none for all that the read rule allows.
        #[serde(default)]
        r#where: Option<Expr>,
    },
    /// Ends a subscription.
    Unsub {
        /// The subscription's id.
        id: String,
    },
    /// Writes a batch in one transaction. The server answers with a `writeResult`.
    Write {
        /// The client's id for the write.
        id: String,
        /// The operations, applied in order.
        ops: Vec<WriteOp>,
    },
}

/// One operation of a `write`, as `ferrobase_data::Op` on the wire.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum WriteOp {
    /// Adds a row.
    Insert {
        /// The collection's address; see `ClientMessage::Sub`.
        collection: String,
        /// The whole row, with its `id`.
        row: Row,
    },
    /// Changes some fields of a row.
    Update {
        /// The collection's address; see `ClientMessage::Sub`.
        collection: String,
        /// The row's `id`.
        id: RowId,
        /// The fields to change.
        set: Row,
    },
    /// Removes a row.
    Delete {
        /// The collection's address; see `ClientMessage::Sub`.
        collection: String,
        /// The row's `id`.
        id: RowId,
    },
}

/// The shape of a write operation with any JSON value in a row. A `write` whose operations parse
/// as this but not as `WriteOp` has a row value that is not a scalar: `invalid_row`, not `invalid_message`.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum OpShape {
    Insert {
        #[serde(rename = "collection")]
        _collection: String,
        #[serde(rename = "row")]
        _row: serde_json::Map<String, serde_json::Value>,
    },
    Update {
        #[serde(rename = "collection")]
        _collection: String,
        #[serde(rename = "id")]
        _id: String,
        #[serde(rename = "set")]
        _set: serde_json::Map<String, serde_json::Value>,
    },
    Delete {
        #[serde(rename = "collection")]
        _collection: String,
        #[serde(rename = "id")]
        _id: String,
    },
}

/// The shape of a `write` frame with any JSON value in a row: see `OpShape`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteShape {
    #[serde(rename = "t")]
    _t: String,
    #[serde(rename = "id")]
    _id: String,
    #[serde(rename = "ops")]
    _ops: Vec<OpShape>,
}

/// The answer to a frame that does not parse as a `ClientMessage`. A `write` with a string `id` gets
/// a `writeResult`, so that the client can settle that write; any other frame gets an `error`, which
/// carries the frame's `id` when it has a string one.
pub fn parse_failure(text: &str, parse_error: &serde_json::Error) -> ServerMessage {
    let frame: serde_json::Value = serde_json::from_str(text).unwrap_or(serde_json::Value::Null);
    let id = frame.get("id").and_then(serde_json::Value::as_str).map(String::from);
    let message = parse_error.to_string();
    match (frame.get("t").and_then(serde_json::Value::as_str), id) {
        (Some("write"), Some(id)) => {
            let code = if serde_json::from_value::<WriteShape>(frame).is_ok() { "invalid_row" } else { "invalid_message" };
            ServerMessage::WriteResult { id, ok: false, seq: None, error: Some(ErrorBody { code: code.into(), message }) }
        }
        (_, id) => ServerMessage::Error { code: "invalid_message".into(), message, id },
    }
}

/// An address that does not parse names no collection: the server answers `unknown_collection`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown collection \"{address}\"")]
pub struct UnknownCollection {
    /// The address as the client sent it.
    pub address: String,
    /// Why it does not parse.
    #[source]
    pub source: NameError,
}

/// Parses the `collection` of a frame.
///
/// # Errors
///
/// `UnknownCollection` for an address that does not parse.
pub fn collection_name(address: &str) -> Result<CollectionName, UnknownCollection> {
    CollectionName::parse(address).map_err(|source| UnknownCollection { address: address.to_string(), source })
}

impl TryFrom<WriteOp> for Op {
    type Error = UnknownCollection;

    fn try_from(op: WriteOp) -> Result<Op, UnknownCollection> {
        Ok(match op {
            WriteOp::Insert { collection, row } => Op::Insert { collection: collection_name(&collection)?, row },
            WriteOp::Update { collection, id, set } => Op::Update { collection: collection_name(&collection)?, id, set },
            WriteOp::Delete { collection, id } => Op::Delete { collection: collection_name(&collection)?, id },
        })
    }
}

/// What a `change` does to a subscription's set of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    /// The row became visible to the subscription: it is new, or it now matches.
    Insert,
    /// A visible row changed and stays visible.
    Update,
    /// The row is no longer visible: it is gone, or it no longer matches.
    Delete,
}

/// The error of a failed `writeResult`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorBody {
    /// One of the error codes of the spec, such as `rule_denied`.
    pub code: String,
    /// A text for a developer.
    pub message: String,
}

/// A frame from the server.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ServerMessage {
    /// The answer to `hello`.
    Ready {
        /// The current sequence number. Every later `commit` has a higher one.
        seq: u64,
    },
    /// The answer to `sub`: the rows at one sequence number.
    Snapshot {
        /// The subscription's id.
        sub: String,
        /// The rows, ordered by `id`.
        rows: Vec<Row>,
        /// The sequence number that the rows include.
        seq: u64,
    },
    /// One row change for one subscription.
    Change {
        /// The subscription's id.
        sub: String,
        /// The sequence number of the commit.
        seq: u64,
        /// What the change does to the subscription.
        event: Event,
        /// The row, for an insert or an update.
        #[serde(skip_serializing_if = "Option::is_none")]
        row: Option<Row>,
        /// The row's `id`, for a delete.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<RowId>,
    },
    /// The end of one commit, sent to each connection, also one with no change from it.
    Commit {
        /// The sequence number of the commit.
        seq: u64,
    },
    /// The answer to `write`.
    WriteResult {
        /// The write's id.
        id: String,
        /// True when the batch committed.
        ok: bool,
        /// The commit's sequence number, when ok.
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        /// Why the batch failed, when not ok.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<ErrorBody>,
    },
    /// A message that failed, other than a `write`.
    Error {
        /// One of the error codes of the spec.
        code: String,
        /// A text for a developer.
        message: String,
        /// The id of the message that failed, when it had one.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_messages_parse_from_the_documented_json() {
        let hello: ClientMessage = serde_json::from_str(r#"{"t":"hello","userId":"alice"}"#).unwrap();
        assert!(matches!(hello, ClientMessage::Hello { user_id } if user_id == "alice"));
        let sub: ClientMessage = serde_json::from_str(r#"{"t":"sub","id":"s1","collection":"notes/notes","where":null}"#).unwrap();
        assert!(matches!(sub, ClientMessage::Sub { r#where: None, .. }));
        let write: ClientMessage = serde_json::from_str(
            r#"{"t":"write","id":"w1","ops":[{"op":"insert","collection":"notes/notes","row":{"id":"n1"}},{"op":"update","collection":"notes/notes","id":"n1","set":{"title":"x"}},{"op":"delete","collection":"notes/notes","id":"n1"}]}"#,
        )
        .unwrap();
        assert!(matches!(write, ClientMessage::Write { ops, .. } if ops.len() == 3));
    }

    #[test]
    fn server_messages_serialize_to_the_documented_json() {
        let commit = serde_json::to_string(&ServerMessage::Commit { seq: 7 }).unwrap();
        assert_eq!(commit, r#"{"t":"commit","seq":7}"#);
        let failed = ServerMessage::WriteResult {
            id: "w1".into(),
            ok: false,
            seq: None,
            error: Some(ErrorBody { code: "rule_denied".into(), message: "no".into() }),
        };
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"t":"writeResult","id":"w1","ok":false,"error":{"code":"rule_denied","message":"no"}}"#
        );
        let delete = ServerMessage::Change { sub: "s1".into(), seq: 3, event: Event::Delete, row: None, id: Some("n1".into()) };
        assert_eq!(serde_json::to_string(&delete).unwrap(), r#"{"t":"change","sub":"s1","seq":3,"event":"delete","id":"n1"}"#);
    }
}
