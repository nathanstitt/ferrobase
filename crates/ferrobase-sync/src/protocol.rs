//! JSON messages of the WebSocket protocol. The TypeScript client is written from the same table.
use ferrobase_data::{Expr, Op, Row};
use serde::{Deserialize, Serialize};

/// A frame from a client. A key that a message does not have makes the frame fail to parse (`invalid_message`):
/// a misspelt key must not pass as a missing one.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", deny_unknown_fields)]
pub enum ClientMessage {
    #[serde(rename_all = "camelCase")]
    Hello {
        user_id: String,
    },
    Sub {
        id: String,
        collection: String,
        #[serde(default)]
        r#where: Option<Expr>,
    },
    Unsub {
        id: String,
    },
    Write {
        id: String,
        ops: Vec<WriteOp>,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum WriteOp {
    Insert { collection: String, row: Row },
    Update { collection: String, id: String, set: Row },
    Delete { collection: String, id: String },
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

impl From<WriteOp> for Op {
    fn from(op: WriteOp) -> Op {
        match op {
            WriteOp::Insert { collection, row } => Op::Insert { collection, row },
            WriteOp::Update { collection, id, set } => Op::Update { collection, id, set },
            WriteOp::Delete { collection, id } => Op::Delete { collection, id },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    Insert,
    Update,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum ServerMessage {
    Ready {
        seq: u64,
    },
    Snapshot {
        sub: String,
        rows: Vec<Row>,
        seq: u64,
    },
    Change {
        sub: String,
        seq: u64,
        event: Event,
        #[serde(skip_serializing_if = "Option::is_none")]
        row: Option<Row>,
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    Commit {
        seq: u64,
    },
    WriteResult {
        id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<ErrorBody>,
    },
    Error {
        code: String,
        message: String,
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
        let sub: ClientMessage = serde_json::from_str(r#"{"t":"sub","id":"s1","collection":"notes","where":null}"#).unwrap();
        assert!(matches!(sub, ClientMessage::Sub { r#where: None, .. }));
        let write: ClientMessage = serde_json::from_str(
            r#"{"t":"write","id":"w1","ops":[{"op":"insert","collection":"notes","row":{"id":"n1"}},{"op":"update","collection":"notes","id":"n1","set":{"title":"x"}},{"op":"delete","collection":"notes","id":"n1"}]}"#,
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
